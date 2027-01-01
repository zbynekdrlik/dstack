use super::*;

mod taken_off;

const TEST_DEVICE: &str = include_str!("../../../../config/test-device.toml");

fn config() -> DeviceConfig {
    DeviceConfig::from_toml(TEST_DEVICE).expect("config/test-device.toml")
}

/// The test device with its state file in `dir`.
fn config_in(dir: &Path) -> DeviceConfig {
    DeviceConfig {
        state_file: dir.join("state.toml"),
        ..config()
    }
}

/// The test device's config text with one line replaced.
fn config_with(line: &str, replacement: &str) -> String {
    let lines: Vec<&str> = TEST_DEVICE.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with(line))
        .unwrap_or_else(|| panic!("the test config has no line starting {line:?}"));
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    out[at] = replacement.to_string();
    out.join("\n")
}

/// The test device's config text with the list `key` (its `key = [` line
/// through the `]` line) replaced by `names`.
fn config_with_list(key: &str, names: &[String]) -> String {
    let mut out = Vec::new();
    let mut skipping = false;
    for line in TEST_DEVICE.lines() {
        if line == format!("{key} = [") {
            let quoted: Vec<String> = names.iter().map(|n| format!("\"{n}\"")).collect();
            out.push(format!("{key} = [{}]", quoted.join(", ")));
            skipping = true;
        } else if skipping {
            skipping = line != "]";
        } else {
            out.push(line.to_string());
        }
    }
    assert!(
        !skipping,
        "the test config's {key} list has no closing line"
    );
    out.join("\n")
}

fn problems(text: &str) -> Vec<String> {
    DeviceConfig::from_toml(text).unwrap_err().problems
}

#[test]
fn a_config_reads_the_test_device() {
    let cfg = config();
    assert_eq!(cfg.name, "test-device");
    assert_eq!(cfg.manufacturer, "iemmixer");
    assert_eq!(cfg.model, "iem-dante");
    assert_eq!(cfg.rx.len(), 32);
    assert_eq!(cfg.tx.len(), 16);
    assert_eq!(cfg.rx[0], "RX 1");
    assert_eq!(cfg.rx[31], "RX 32");
    assert_eq!(cfg.tx[0], "TX 1");
    assert_eq!(cfg.tx[15], "TX 16");
    assert_eq!(cfg.sample_rate, 96_000);
    assert_eq!(cfg.encoding, 24);
    assert_eq!(cfg.latency_ns, 1_000_000);
    assert_eq!(cfg.block, 32, "B defaults to 32");
    assert_eq!(cfg.work_margin, 96, "W defaults to 1 ms");
    assert_eq!(cfg.tx_latency_ns, None);
    assert_eq!(
        cfg.advertised_latency_ns(),
        1_000_000,
        "TX advertises the RX latency"
    );
    assert_eq!(cfg.tx_margin_ns, 250_000);
    assert_eq!(cfg.tx_fpp_max, 32);
    assert_eq!(
        cfg.arc_rx_fpp, None,
        "left out: an ARC-resolved transmitter is asked for 16"
    );
    assert_eq!(
        (cfg.pump_cpu, cfg.io_cpu, cfg.rx_cpu),
        (None, None, None),
        "no CPU pinned"
    );
    assert_eq!(cfg.rx_thread_cpu(), None);
    assert_eq!(
        cfg.state_file,
        PathBuf::from("/var/lib/iem-dante/state.toml")
    );
}

#[test]
fn names_follow_the_dante_rules() {
    let d31 = "a".repeat(31);
    let d32 = "a".repeat(32);
    // Device names: A-Z a-z 0-9 and '-', 1 to 31, no '-' at either end.
    assert!(valid_device_name(&d31));
    assert!(valid_device_name("test-device"));
    assert!(valid_device_name("Box2"));
    assert!(valid_device_name("x"));
    assert!(!valid_device_name(&d32));
    assert!(!valid_device_name(""));
    for bad in [
        "a@b", "a=b", "a.b", "a b", "a_b", "-ab", "ab-", "-", "a\u{e9}",
    ] {
        assert!(!valid_device_name(bad), "{bad:?} is no device name");
    }
    // Channel names: printable ASCII, 1 to 31, none of Dante's `= . @`.
    assert!(valid_channel_name(&d31));
    assert!(valid_channel_name("TX 1"));
    assert!(valid_channel_name("x"));
    assert!(valid_channel_name("Mix-3 (L) ~#!"));
    assert!(!valid_channel_name(&d32));
    assert!(!valid_channel_name(""));
    for bad in [
        "a@b", "a=b", "a.b", "a\tb", "a\nb", "a\u{7f}", "\u{e9}", "a\u{0}",
    ] {
        assert!(!valid_channel_name(bad), "{bad:?} is no channel name");
    }
    // The 31 limit counts bytes, so a multi-byte character cannot slip under it.
    assert!(!valid_channel_name(&format!("{}\u{e9}", "a".repeat(29))));
}

#[test]
fn a_state_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let mut state = DeviceState::load_or_default(&cfg).unwrap();
    state.tx[2] = "Mix 3".into();
    state.rx[31] = "Return 32".into();
    state.save(&cfg.state_file).unwrap();
    // A restart: the config's defaults again, the state file read anew.
    let back = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(back, state);
    assert_eq!(back.tx[2], "Mix 3");
    assert_eq!(back.tx[1], "TX 2");
    assert_eq!(back.rx[31], "Return 32");
    // The rename is written over: no temporary file is left beside it.
    let names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["state.toml"]);
}

#[test]
fn a_second_save_replaces_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let mut state = DeviceState::from_config(&cfg);
    state.tx[0] = "First".into();
    state.save(&cfg.state_file).unwrap();
    state.tx[0] = "Second".into();
    state.save(&cfg.state_file).unwrap();
    assert_eq!(DeviceState::load_or_default(&cfg).unwrap().tx[0], "Second");
}

#[test]
fn a_missing_state_is_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let state = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(state.name, "test-device");
    assert_eq!(state.rx, cfg.rx);
    assert_eq!(state.tx, cfg.tx);
    assert_eq!(state, DeviceState::from_config(&cfg));
    // Reading writes nothing.
    assert!(!cfg.state_file.exists());
}

#[test]
fn a_state_that_cannot_follow_the_config_is_refused() {
    // A config with fewer channels cuts the state only where nothing of
    // its own would go (#72): a channel past the config's count that
    // carries a rename refuses the start, by number and kind.
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let path = cfg.state_file.display().to_string();

    let mut more_tx = DeviceState::from_config(&cfg);
    more_tx.tx.push("zyxq 17".into());
    more_tx.save(&cfg.state_file).unwrap();
    let err = DeviceState::load_or_default(&cfg).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    let message = err.to_string();
    assert!(message.contains(&path), "{message}");
    assert!(
        message.contains(
            "17 TX channels, the config 16: \
             a renamed TX channel past the config's count (channel 17)"
        ),
        "{message}"
    );
    assert!(!message.contains("zyxq"), "{message} echoes a name");

    let mut more_rx = DeviceState::from_config(&cfg);
    more_rx.rx.push("zyxq 33".into());
    more_rx.save(&cfg.state_file).unwrap();
    let message = DeviceState::load_or_default(&cfg).unwrap_err().to_string();
    assert!(message.contains(&path), "{message}");
    assert!(
        message.contains(
            "33 RX channels, the config 32: \
             a renamed RX channel past the config's count (channel 33)"
        ),
        "{message}"
    );
    assert!(!message.contains("zyxq"), "{message} echoes a name");
}

#[test]
fn a_state_with_a_bad_name_is_refused_by_number_never_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    type Edit = fn(&mut DeviceState);
    let cases: [(Edit, &str); 6] = [
        (
            |s| s.tx[2] = "zyxq.name".into(),
            "TX channel 3: not a valid",
        ),
        (|s| s.rx[4] = String::new(), "RX channel 5: not a valid"),
        (|s| s.name = "zyxq name".into(), "name: not a valid"),
        // Names compare as mDNS does, without case.
        (
            |s| s.tx[5] = "tx 1".into(),
            "TX channel 6: the same name as channel 1",
        ),
        (
            |s| s.rx[9] = "RX 2".into(),
            "RX channel 10: the same name as channel 2",
        ),
        // A TX name that is another channel's default would be its mDNS name too.
        (
            |s| s.tx[0] = "TX 2".into(),
            "TX channel 1: the default name of channel 2",
        ),
    ];
    for (edit, want) in cases {
        let mut state = DeviceState::from_config(&cfg);
        edit(&mut state);
        state.save(&cfg.state_file).unwrap();
        let message = DeviceState::load_or_default(&cfg).unwrap_err().to_string();
        assert!(message.contains(want), "{message} lacks {want:?}");
        assert!(
            message.contains(&cfg.state_file.display().to_string()),
            "{message}"
        );
        assert!(!message.contains("zyxq"), "{message} echoes a name");
    }
}

#[test]
fn a_state_file_that_is_no_state_is_refused_without_echoing_it() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    for text in [
        "name = \"zyxqname\"\nrx = [\n",
        "zyxqname = 1\n",
        "name = 3\n",
    ] {
        fs::write(&cfg.state_file, text).unwrap();
        let err = DeviceState::load_or_default(&cfg).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{text:?}");
        let message = err.to_string();
        assert!(
            message.contains(&cfg.state_file.display().to_string()),
            "{message}"
        );
        assert!(message.contains("line "), "{message}");
        assert!(!message.contains("zyxq"), "{message} echoes the file");
    }
}

#[test]
fn an_unreadable_state_file_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    // A directory where the file should be: it exists, yet cannot be read.
    fs::create_dir(&cfg.state_file).unwrap();
    let err = DeviceState::load_or_default(&cfg).unwrap_err();
    assert!(
        err.to_string()
            .contains(&cfg.state_file.display().to_string()),
        "{err}"
    );
}

#[test]
fn a_save_into_a_missing_directory_fails_naming_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing").join("state.toml");
    let cfg = config_in(dir.path());
    let err = DeviceState::from_config(&cfg).save(&path).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert!(
        err.to_string().contains(&path.display().to_string()),
        "{err}"
    );
    let err = DeviceState::from_config(&cfg)
        .save(Path::new("/"))
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
}

/// The names in `dir`, sorted.
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_writable_state_folder_passes_the_check_and_keeps_nothing_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    // No state file yet: the check leaves the folder empty.
    DeviceState::check_writable(&cfg.state_file).unwrap();
    assert_eq!(listing(dir.path()), Vec::<String>::new());
    // A state file and a temporary file a crash left: the state stays as it
    // was, the leftover goes (save would overwrite it anyway).
    let state = DeviceState::from_config(&cfg);
    state.save(&cfg.state_file).unwrap();
    let saved = fs::read(&cfg.state_file).unwrap();
    fs::write(dir.path().join("state.toml.tmp"), b"a torn write").unwrap();
    DeviceState::check_writable(&cfg.state_file).unwrap();
    assert_eq!(listing(dir.path()), ["state.toml"]);
    assert_eq!(fs::read(&cfg.state_file).unwrap(), saved);
}

#[test]
fn a_state_folder_that_cannot_be_written_fails_the_check_naming_the_file() {
    let dir = tempfile::tempdir().unwrap();
    // A folder that is not there, and a file where the folder should be:
    // refused whoever runs the test (root too).
    let missing = dir.path().join("missing").join("state.toml");
    let blocker = dir.path().join("a-file");
    fs::write(&blocker, b"not a folder").unwrap();
    let under_a_file = blocker.join("state.toml");
    for path in [&missing, &under_a_file] {
        let err = DeviceState::check_writable(path).unwrap_err();
        assert!(
            err.to_string().contains(&path.display().to_string()),
            "{err}"
        );
    }
    assert_eq!(
        DeviceState::check_writable(&missing).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        DeviceState::check_writable(Path::new("/"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(listing(dir.path()), ["a-file"]);
}

#[test]
fn the_tx_side_settings_are_read() {
    let text = config_with(
        "latency_ns =",
        "latency_ns = 1000000\ntx_latency_ns = 250000\ntx_margin_ns = 30000\ntx_fpp_max = 16",
    );
    let cfg = DeviceConfig::from_toml(&text).unwrap();
    assert_eq!(cfg.latency_ns, 1_000_000, "the RX playout stays");
    assert_eq!(cfg.advertised_latency_ns(), 250_000);
    assert_eq!((cfg.tx_margin_ns, cfg.tx_fpp_max), (30_000, 16));
}

#[test]
fn the_fpp_asked_of_an_arc_resolved_transmitter_is_read() {
    // #72 phase F: fewer frames a packet than the card's guessed 16.
    let text = config_with("latency_ns =", "latency_ns = 1000000\narc_rx_fpp = 4");
    let cfg = DeviceConfig::from_toml(&text).unwrap();
    assert_eq!(cfg.arc_rx_fpp, Some(4));
    assert_eq!(cfg.tx_fpp_max, 32, "the TX side's own");
}

#[test]
fn the_advertised_latency_covers_a_packet_its_margin_and_the_send_slack() {
    // The review of PR #84 (#72 phase F): a receiver plays our audio the
    // advertised latency after its stamp, and our packet leaves tx_fpp_max
    // frames + tx_margin_ns after its first sample, give or take the send
    // time's spread on the realtime box (p99.9 50 us). A config whose sum
    // passes the latency is refused, naming fields and numbers only.
    let tx = |lines: &str| config_with("latency_ns =", &format!("latency_ns = 1000000\n{lines}"));
    let refusal = vec![
        "tx_latency_ns (latency_ns when it is left out): \
         below tx_fpp_max frames + tx_margin_ns + 50000 ns"
            .to_string(),
    ];
    // The box's settings: 8 frames at 96 kHz (83 334 ns) + 30 000 + 50 000
    // ns = 163 334 ns within 0.25 ms; at that edge too, not 1 ns below it.
    let cfg = DeviceConfig::from_toml(&tx(
        "tx_latency_ns = 250000\ntx_margin_ns = 30000\ntx_fpp_max = 8",
    ))
    .unwrap();
    assert_eq!(cfg.advertised_latency_ns(), 250_000);
    DeviceConfig::from_toml(&tx(
        "tx_latency_ns = 163334\ntx_margin_ns = 30000\ntx_fpp_max = 8",
    ))
    .unwrap();
    assert_eq!(
        problems(&tx(
            "tx_latency_ns = 163333\ntx_margin_ns = 30000\ntx_fpp_max = 8"
        )),
        refusal
    );
    // The defaults: 32 frames (333 334 ns) + 250 000 + 50 000 ns within the
    // test device's 1 ms; 0.25 ms with them is refused.
    assert_eq!(config().advertised_latency_ns(), 1_000_000);
    assert_eq!(problems(&tx("tx_latency_ns = 250000")), refusal);
    // Without tx_latency_ns our channels advertise latency_ns.
    DeviceConfig::from_toml(&config_with("latency_ns =", "latency_ns = 633334")).unwrap();
    assert_eq!(
        problems(&config_with("latency_ns =", "latency_ns = 633333")),
        refusal
    );
    // At 48 kHz 32 frames are 666 667 ns: 966 667 ns within 1 ms.
    let at_48k = config_with("sample_rate =", "sample_rate = 48000");
    DeviceConfig::from_toml(&at_48k).unwrap();
    assert_eq!(
        problems(&format!("{at_48k}\ntx_latency_ns = 966666")),
        refusal
    );
}

#[test]
fn the_threads_cpus_are_read_and_bounded() {
    let text = config_with(
        "latency_ns =",
        "latency_ns = 1000000\npump_cpu = 3\nio_cpu = 2",
    );
    let cfg = DeviceConfig::from_toml(&text).unwrap();
    assert_eq!((cfg.pump_cpu, cfg.io_cpu), (Some(3), Some(2)));
    assert_eq!(cfg.rx_thread_cpu(), Some(2), "RX on io_cpu without rx_cpu");
    // The bound is the OS's own (v0.6.27): 64 on Windows, MAX_CPU elsewhere.
    let limit = max_cpu_for(crate::clock::Os::current());
    for field in ["pump_cpu", "io_cpu", "rx_cpu"] {
        let found = problems(&config_with(
            "latency_ns =",
            &format!("latency_ns = 1000000\n{field} = {limit}"),
        ));
        assert_eq!(found, vec![format!("{field}: 0 to {}", limit - 1)]);
    }
    DeviceConfig::from_toml(&config_with(
        "latency_ns =",
        &format!("latency_ns = 1000000\nio_cpu = {}", limit - 1),
    ))
    .unwrap();
}

#[test]
fn the_block_is_16_to_256_and_the_work_margin_at_least_one_block() {
    // #72: B 16 halves the block and lets W go down to 16 (mic to in-ear
    // under 1 ms); a config without `block` keeps 32.
    let with = |lines: &str| config_with("latency_ns =", &format!("latency_ns = 1000000\n{lines}"));
    let cfg = DeviceConfig::from_toml(&with("block = 16")).unwrap();
    assert_eq!((cfg.block, cfg.work_margin), (16, 96));
    let cfg = DeviceConfig::from_toml(&with("block = 32")).unwrap();
    assert_eq!(cfg.block, 32);
    // dasio: the DAW's buffer is the block, up to 256 (W at least one).
    for block in [64, 128, 256] {
        let cfg =
            DeviceConfig::from_toml(&with(&format!("block = {block}\nwork_margin = {block}")))
                .unwrap();
        assert_eq!((cfg.block, cfg.work_margin), (block, block));
    }
    // Any other block is refused naming the field, one problem.
    for block in [0, 8, 24, 31, 33, 48, 512, 4096] {
        assert_eq!(
            problems(&with(&format!("block = {block}"))),
            vec!["block: 16, 32, 64, 128 or 256 frames".to_string()],
            "{block}"
        );
    }
    // W 16 with block 16, never with block 32 (the default).
    let cfg = DeviceConfig::from_toml(&with("block = 16\nwork_margin = 16")).unwrap();
    assert_eq!((cfg.block, cfg.work_margin), (16, 16));
    assert_eq!(
        problems(&with("work_margin = 16")),
        vec!["work_margin: 32 to 4096 samples".to_string()]
    );
    assert_eq!(
        problems(&with("block = 32\nwork_margin = 16")),
        vec!["work_margin: 32 to 4096 samples".to_string()]
    );
    // Below the block at 16; the top stays 4096.
    assert_eq!(
        problems(&with("block = 16\nwork_margin = 15")),
        vec!["work_margin: 16 to 4096 samples".to_string()]
    );
    DeviceConfig::from_toml(&with("block = 16\nwork_margin = 4096")).unwrap();
    assert_eq!(
        problems(&with("block = 16\nwork_margin = 4097")),
        vec!["work_margin: 16 to 4096 samples".to_string()]
    );
    // dstack #688: the RX margin from W to the same top.
    for m in [96, 4096] {
        let cfg = DeviceConfig::from_toml(&with(&format!("rx_work_margin = {m}"))).unwrap();
        assert_eq!(cfg.rx_work_margin, Some(m));
    }
    // dstack #692: off when left out.
    assert!(!DeviceConfig::from_toml(&with("")).unwrap().main_audio);
    assert!(
        DeviceConfig::from_toml(&with("main_audio = true"))
            .unwrap()
            .main_audio
    );
    for m in [95, 4097] {
        assert_eq!(
            problems(&with(&format!("rx_work_margin = {m}"))),
            vec!["rx_work_margin: work_margin to 4096 samples".to_string()]
        );
    }
    // W below a larger block is refused at that block.
    assert_eq!(
        problems(&with("block = 64\nwork_margin = 48")),
        vec!["work_margin: 64 to 4096 samples".to_string()]
    );
    // A refused block bounds W at the default's 32: one problem a field.
    assert_eq!(
        problems(&with("block = 8\nwork_margin = 16")),
        vec![
            "block: 16, 32, 64, 128 or 256 frames".to_string(),
            "work_margin: 32 to 4096 samples".to_string(),
        ]
    );
}

#[test]
fn the_config_is_checked_field_by_field() {
    let cases = [
        (
            config_with("name =", "name = \"bad name\""),
            "name: not a valid Dante device name",
        ),
        (
            config_with("manufacturer =", "manufacturer = \"\""),
            "manufacturer: 1 to 31",
        ),
        (
            config_with("model =", "model = \"m\u{e9}\""),
            "model: 1 to 31",
        ),
        (
            config_with("sample_rate =", "sample_rate = 22050"),
            "sample_rate: 22050 Hz is not one of",
        ),
        (
            config_with("encoding =", "encoding = 20"),
            "encoding: 20 bits is not one of",
        ),
        (
            config_with("latency_ns =", "latency_ns = 0"),
            "latency_ns: 1 to 4294967295",
        ),
        (
            config_with("latency_ns =", "latency_ns = 4294967296"),
            "latency_ns: 1 to 4294967295",
        ),
        (
            config_with("state_file =", "state_file = \"\""),
            "state_file: empty",
        ),
        (
            config_with("latency_ns =", "latency_ns = 1000000\ntx_latency_ns = 0"),
            "tx_latency_ns: 1 to 4294967295",
        ),
        (
            config_with(
                "latency_ns =",
                "latency_ns = 1000000\ntx_margin_ns = 1000001",
            ),
            "tx_margin_ns: 0 to 1000000",
        ),
        (
            config_with("latency_ns =", "latency_ns = 1000000\ntx_fpp_max = 1"),
            "tx_fpp_max: 2 to 32",
        ),
        (
            config_with("latency_ns =", "latency_ns = 1000000\ntx_fpp_max = 33"),
            "tx_fpp_max: 2 to 32",
        ),
        // 300 frames would also pass 1 ms: one problem, the field's own.
        (
            config_with("latency_ns =", "latency_ns = 1000000\ntx_fpp_max = 300"),
            "tx_fpp_max: 2 to 32",
        ),
        (
            config_with("latency_ns =", "latency_ns = 1000000\narc_rx_fpp = 1"),
            "arc_rx_fpp: 2 to 32",
        ),
        (
            config_with("latency_ns =", "latency_ns = 1000000\narc_rx_fpp = 33"),
            "arc_rx_fpp: 2 to 32",
        ),
        (
            config_with("latency_ns =", "latency_ns = 250000"),
            "tx_latency_ns (latency_ns when it is left out): below tx_fpp_max frames",
        ),
        (
            config_with("latency_ns =", "latency_ns = 1000000\nwork_margin = 31"),
            "work_margin: 32 to 4096 samples",
        ),
        (
            config_with("latency_ns =", "latency_ns = 1000000\nwork_margin = 4097"),
            "work_margin: 32 to 4096 samples",
        ),
    ];
    for (text, want) in cases {
        let found = problems(&text);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with(want), "{found:?} lacks {want:?}");
    }
    // The edges that are allowed (the advertised latency covers a packet,
    // its margin and the send slack: the RX playout's 1 ns and the margin's
    // 1 ms beside a TX latency of their own).
    for (line, ok) in [
        ("latency_ns =", "latency_ns = 4294967295"),
        ("latency_ns =", "latency_ns = 1\ntx_latency_ns = 1000000"),
        ("latency_ns =", "latency_ns = 1000000\nwork_margin = 32"),
        (
            "latency_ns =",
            "latency_ns = 1000000\ntx_latency_ns = 4294967295",
        ),
        ("latency_ns =", "latency_ns = 1000000\ntx_margin_ns = 0"),
        (
            "latency_ns =",
            "latency_ns = 1000000\ntx_latency_ns = 2000000\ntx_margin_ns = 1000000",
        ),
        ("latency_ns =", "latency_ns = 1000000\ntx_fpp_max = 2"),
        ("latency_ns =", "latency_ns = 1000000\narc_rx_fpp = 2"),
        ("latency_ns =", "latency_ns = 1000000\narc_rx_fpp = 32"),
        ("latency_ns =", "latency_ns = 1000000\nwork_margin = 4096"),
        ("sample_rate =", "sample_rate = 48000"),
        ("encoding =", "encoding = 32"),
        (
            "manufacturer =",
            "manufacturer = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"",
        ),
    ] {
        DeviceConfig::from_toml(&config_with(line, ok)).unwrap();
    }
    assert_eq!(
        problems(&config_with(
            "manufacturer =",
            "manufacturer = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\""
        ))
        .len(),
        1
    );
}

#[test]
fn a_config_channel_problem_names_its_number_never_its_name() {
    let text = TEST_DEVICE
        .replace("\"TX 3\"", "\"zyxq.three\"")
        .replace("\"RX 7\"", "\"RX 1\"");
    let found = problems(&text);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found[0].starts_with("RX channel 7: the same name as channel 1"),
        "{found:?}"
    );
    assert!(
        found[1].starts_with("TX channel 3: not a valid Dante channel name"),
        "{found:?}"
    );
    assert!(!found.join(" ").contains("zyxq"), "{found:?}");
}

#[test]
fn a_config_may_have_no_channels_but_not_too_many() {
    let cfg = DeviceConfig::from_toml(&config_with_list("tx", &[])).unwrap();
    assert!(cfg.tx.is_empty());
    assert_eq!(cfg.rx.len(), 32);

    let names = |n: usize| -> Vec<String> { (1..=n).map(|i| format!("R{i}")).collect() };
    let found = problems(&config_with_list("rx", &names(MAX_CHANNELS + 1)));
    assert_eq!(
        found,
        [format!(
            "RX: {} channels, at most {MAX_CHANNELS}",
            MAX_CHANNELS + 1
        )]
    );
    let cfg = DeviceConfig::from_toml(&config_with_list("rx", &names(MAX_CHANNELS))).unwrap();
    assert_eq!(cfg.rx.len(), MAX_CHANNELS);
}

#[test]
fn a_config_parse_error_gives_a_line_and_no_value() {
    let text = config_with("sample_rate =", "sample_rate = \"zyxqrate\"");
    let found = problems(&text);
    assert_eq!(found.len(), 1, "{found:?}");
    let line = TEST_DEVICE
        .lines()
        .position(|l| l.starts_with("sample_rate ="))
        .unwrap()
        + 1;
    assert!(found[0].starts_with(&format!("line {line}: ")), "{found:?}");
    assert!(!found[0].contains("zyxq"), "{found:?}");

    let found = problems(&format!("{TEST_DEVICE}\nzyxqfield = 1\n"));
    assert!(!found[0].contains("zyxq"), "{found:?}");
    let err = DeviceConfig::from_toml("name = \"x\"").unwrap_err();
    assert!(err.to_string().starts_with("device config: "), "{err}");
}

#[test]
fn a_config_parse_error_names_a_schema_key() {
    // dasio, 15.11.2026: a config without `state_file` read
    // "missing field `…`" and the operator could not tell which.
    let found = problems(&config_with("state_file =", ""));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("missing field `state_file`"), "{found:?}");

    let found = problems(&format!(
        "{TEST_DEVICE}\n[[subscribe]]\nrx = 1\nzyxqkey = 1\n"
    ));
    assert!(found[0].contains("unknown field `\u{2026}`"), "{found:?}");
    assert!(found[0].contains("`tx_device`"), "{found:?}");
    assert!(!found[0].contains("zyxq"), "{found:?}");

    let found = problems(&format!("{TEST_DEVICE}\nstate_flie = 1\n"));
    assert!(found[0].contains("unknown field `\u{2026}`"), "{found:?}");
    assert!(found[0].contains("`state_file`"), "{found:?}");
    assert!(!found[0].contains("flie"), "{found:?}");

    let found = problems(&format!("{TEST_DEVICE}\ntiming = \"zyxqprofile\"\n"));
    assert!(found[0].contains("`low_latency`"), "{found:?}");
    assert!(!found[0].contains("zyxq"), "{found:?}");
}

#[test]
fn a_typed_key_holding_a_backtick_stays_cut_whole() {
    // serde backticks a typed key raw, so a backtick inside it must not
    // close the span and print the rest of the key.
    for key in [
        "\"zyxq`zyxw\"",
        "\"zyxq`, expected `state_file`, `zyxw\"",
        "'zyxq\\'",
    ] {
        let found = problems(&format!("{TEST_DEVICE}\n{key} = 1\n"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(!found[0].contains("zyx"), "{key}: {found:?}");
        assert!(found[0].contains("`state_file`"), "{key}: {found:?}");
    }
    let found = problems(&format!("{TEST_DEVICE}\ntiming = \"zyxq`zyxw\"\n"));
    assert!(!found[0].contains("zyx"), "{found:?}");
    assert!(found[0].contains("`low_latency`"), "{found:?}");
    let found = problems(&format!(
        "{TEST_DEVICE}\ntiming = {{ \"zyxq`, expected `normal`, `zyxw\" = 1 }}\n"
    ));
    assert!(!found[0].contains("zyx"), "{found:?}");
    assert!(found[0].contains("`low_latency`"), "{found:?}");
    let found = problems(&format!(
        "{TEST_DEVICE}\n[[subscribe]]\nrx = 1\n\"zyx`, expected `rx`, `zyxw\" = 1\n"
    ));
    assert!(!found[0].contains("zyx"), "{found:?}");
    assert!(found[0].contains("`tx_channel`"), "{found:?}");
}

#[test]
fn a_quoted_value_stays_cut_even_when_it_reads_as_a_key() {
    let found = problems(&config_with(
        "sample_rate =",
        "sample_rate = \"state_file\"",
    ));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("\"\u{2026}\""), "{found:?}");
    assert!(!found[0].contains("state_file"), "{found:?}");
}

#[test]
fn redact_keeps_the_quote_marks_and_drops_what_they_hold() {
    assert_eq!(
        redact("a \"b\" c `d` e", &[]),
        "a \"\u{2026}\" c `\u{2026}` e"
    );
    assert_eq!(redact("x \"a\\\"b\" y", &[]), "x \"\u{2026}\" y");
    assert_eq!(redact("open \"never closed", &[]), "open \"\u{2026}\"");
    assert_eq!(redact("plain", &[]), "plain");
}

#[test]
fn redact_keeps_a_backticked_key_whole_and_cuts_the_rest() {
    let keys = &["state_file", "rx"];
    assert_eq!(
        redact("missing field `state_file`", keys),
        "missing field `state_file`"
    );
    assert_eq!(
        redact("unknown field `state_flie`, expected `rx` or `tx`", keys),
        "unknown field `\u{2026}`, expected `rx` or `\u{2026}`"
    );
    // A quoted value stays cut even when its text is a key.
    assert_eq!(redact("got \"rx\" here", keys), "got \"\u{2026}\" here");
    // A span is compared as written: an escape keeps its backslash.
    assert_eq!(redact("`r\\x`", keys), "`\u{2026}`");
    // An unclosed span is cut, even when what it holds is a key.
    assert_eq!(redact("open `rx", keys), "open `\u{2026}`");
}

/// The backticked names after "expected" in serde's own message.
fn expected_names(message: &str) -> Vec<String> {
    let at = message
        .find("expected")
        .unwrap_or_else(|| panic!("no expected list in {message:?}"));
    message[at..]
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

#[test]
fn the_config_keys_are_the_schema_s_serde_keys() {
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct Timing {
        timing: TimingProfile,
    }
    let config = toml::from_str::<DeviceConfig>("zz = 1").unwrap_err();
    let declared = toml::from_str::<Declared>("zz = 1").unwrap_err();
    let timing = toml::from_str::<Timing>("timing = \"zz\"").unwrap_err();
    let mut serde_keys: Vec<String> = [config, declared, timing]
        .iter()
        .flat_map(|e| expected_names(e.message()))
        .collect();
    assert!(
        serde_keys.contains(&"state_file".to_string()),
        "{serde_keys:?}"
    );
    assert!(
        serde_keys.contains(&"tx_device".to_string()),
        "{serde_keys:?}"
    );
    assert!(serde_keys.contains(&"normal".to_string()), "{serde_keys:?}");
    serde_keys.sort();
    serde_keys.dedup();
    let mut ours: Vec<String> = CONFIG_KEYS.iter().map(|k| k.to_string()).collect();
    ours.sort();
    ours.dedup();
    assert_eq!(ours.len(), CONFIG_KEYS.len(), "a key is listed twice");
    assert_eq!(ours, serde_keys);
}

// ---- RX subscriptions (phase B, plan Task 5) ----

fn sub(channel: &str, device: &str) -> Subscription {
    Subscription {
        tx_channel: channel.to_string(),
        tx_device: device.to_string(),
    }
}

/// A phase A state file: the names only, RX 32 renamed.
fn phase_a_state() -> String {
    let quoted = |names: Vec<String>| {
        names
            .iter()
            .map(|n| format!("\"{n}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut rx: Vec<String> = (1..=31).map(|i| format!("RX {i}")).collect();
    rx.push("Return 32".to_string());
    let tx: Vec<String> = (1..=16).map(|i| format!("TX {i}")).collect();
    format!(
        "name = \"test-device\"\nrx = [{}]\ntx = [{}]\n",
        quoted(rx),
        quoted(tx)
    )
}

#[test]
fn a_phase_a_state_file_loads_without_subscriptions() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    fs::write(&cfg.state_file, phase_a_state()).unwrap();
    let state = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(state.rx[31], "Return 32");
    assert!(state.subscriptions.is_empty());
    assert_eq!(state.subscription(0), None);
    assert_eq!(state.subscription(99), None);
    // A state without subscriptions is written as phase A wrote it.
    state.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(!text.contains("subscriptions"), "{text}");
    assert_eq!(DeviceState::load_or_default(&cfg).unwrap(), state);
    // So is one whose subscriptions were all removed again.
    let mut emptied = state.clone();
    assert!(emptied.set_subscription(&cfg, 3, Some(sub("TX 1", "peer-device"))));
    assert!(emptied.set_subscription(&cfg, 3, None));
    assert_eq!(emptied.subscriptions.len(), 32);
    emptied.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(!text.contains("subscriptions"), "{text}");
}

#[test]
fn a_subscription_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let mut state = DeviceState::load_or_default(&cfg).unwrap();
    assert!(state.set_subscription(&cfg, 1, Some(sub("TX 1", "peer-device"))));
    assert!(state.set_subscription(&cfg, 31, Some(sub("TX 16", "test-device"))));
    // No RX channel 33.
    assert!(!state.set_subscription(&cfg, 32, Some(sub("TX 1", "peer-device"))));
    assert!(!state.set_subscription(&cfg, 32, None));
    assert_eq!(state.subscriptions.len(), 32);
    state.save(&cfg.state_file).unwrap();
    // The file lists the subscribed channels by number, nothing else.
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert_eq!(text.matches("[[subscriptions]]").count(), 2, "{text}");
    assert!(text.contains("rx = 2\n"), "{text}");
    assert!(text.contains("rx = 32\n"), "{text}");
    let back = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(back, state);
    assert_eq!(back.subscription(1), Some(&sub("TX 1", "peer-device")));
    assert_eq!(back.subscription(31), Some(&sub("TX 16", "test-device")));
    assert_eq!(back.subscription(0), None);
    // A file that lists only a low channel loads as one entry per channel.
    let mut low = DeviceState::from_config(&cfg);
    assert!(low.set_subscription(&cfg, 0, Some(sub("TX 2", "peer-device"))));
    low.save(&cfg.state_file).unwrap();
    let back = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(back.subscriptions.len(), 32);
    assert_eq!(back.subscription(0), Some(&sub("TX 2", "peer-device")));
}

/// dstack #207: our own multicast TX flows a controller created are kept
/// by slot (from 0) and channels, one per slot, in slot order; a file
/// without them (every file before) loads with none, and a state without
/// them writes no `multicast` key.
#[test]
fn saved_multicast_flows_survive_a_restart_and_an_older_file_loads_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    fs::write(&cfg.state_file, phase_a_state()).unwrap();
    let mut state = DeviceState::load_or_default(&cfg).unwrap();
    assert!(state.multicast.is_empty());
    state.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(!text.contains("multicast"), "{text}");
    let flow = |slot, channels: &[u16]| SavedMulticast {
        slot,
        channels: channels.to_vec(),
    };
    state.set_multicast(4, &[3, 1]);
    state.set_multicast(1, &[2]);
    // A new flow in a slot replaces the one saved there.
    state.set_multicast(4, &[5]);
    assert_eq!(state.multicast, [flow(1, &[2]), flow(4, &[5])]);
    state.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert_eq!(text.matches("[[multicast]]").count(), 2, "{text}");
    assert!(text.contains("slot = 4\nchannels = [5]\n"), "{text}");
    assert_eq!(DeviceState::load_or_default(&cfg).unwrap(), state);
    // A delete drops only its slot; a slot without one changes nothing.
    state.remove_multicast(4);
    state.remove_multicast(7);
    assert_eq!(state.multicast, [flow(1, &[2])]);
    state.remove_multicast(1);
    state.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(!text.contains("multicast"), "{text}");
    assert_eq!(DeviceState::load_or_default(&cfg).unwrap(), state);
}

#[test]
fn a_wrong_length_list_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let path = cfg.state_file.display().to_string();
    let entry = |rx: &str| {
        format!(
            "\n[[subscriptions]]\nrx = {rx}\ntx_channel = \"zyxqchan\"\n\
             tx_device = \"zyxqdev\"\n"
        )
    };
    let base = phase_a_state();
    // Past the RX channels, past any device's, channel 0, a channel twice,
    // not a number, an unknown field.
    for (text, want) in [
        (
            format!("{base}{}", entry("33")),
            "a subscription of RX channel 33, the config has 32 RX channels",
        ),
        // Any device's most channels are read, then refused by the config.
        (
            format!("{base}{}", entry("512")),
            "a subscription of RX channel 512, the config has 32 RX channels",
        ),
        (
            format!("{base}{}", entry("513")),
            "RX channel 513: no device has it (1 to 512)",
        ),
        (format!("{base}{}", entry("100000")), "RX channel 100000"),
        (format!("{base}{}", entry("0")), "RX channel 0"),
        (
            format!("{base}{}{}", entry("2"), entry("2")),
            "RX channel 2 is subscribed twice",
        ),
        (format!("{base}{}", entry("\"zyxq\"")), "line "),
        (format!("{base}{}zyxqfield = 1\n", entry("1")), "line "),
    ] {
        fs::write(&cfg.state_file, &text).unwrap();
        let err = DeviceState::load_or_default(&cfg).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{text}");
        let message = err.to_string();
        assert!(message.contains(&path), "{message}");
        assert!(message.contains(want), "{message} lacks {want:?}");
        assert!(!message.contains("zyxq"), "{message} echoes the file");
    }
    // In memory: one entry per RX channel or none.
    let mut state = DeviceState::from_config(&cfg);
    state.subscriptions = vec![None; 5];
    assert_eq!(
        state.problems(&cfg),
        ["5 subscription entries, the config has 32 RX channels"]
    );
    state.subscriptions = vec![None; 32];
    assert!(state.problems(&cfg).is_empty());
    state.subscriptions = Vec::new();
    assert!(state.problems(&cfg).is_empty());
}

#[test]
fn a_subscription_to_an_invalid_name_is_refused_by_number() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    for (s, want) in [
        (
            sub("zyxq.chan", "peer-device"),
            "RX channel 4: a subscription to an invalid channel name",
        ),
        (
            sub("", "peer-device"),
            "RX channel 4: a subscription to an invalid channel name",
        ),
        (
            sub("TX 1", "zyxq dev"),
            "RX channel 4: a subscription to an invalid device name",
        ),
        (
            sub("TX 1", "-zyxq"),
            "RX channel 4: a subscription to an invalid device name",
        ),
    ] {
        let mut state = DeviceState::from_config(&cfg);
        // set_subscription refuses it; a hand-edited file may still hold it.
        assert!(!state.set_subscription(&cfg, 3, Some(s.clone())));
        assert!(state.subscriptions.is_empty());
        state.subscriptions = vec![None; 32];
        state.subscriptions[3] = Some(s);
        state.save(&cfg.state_file).unwrap();
        let message = DeviceState::load_or_default(&cfg).unwrap_err().to_string();
        assert!(message.contains(want), "{message} lacks {want:?}");
        assert!(!message.contains("zyxq"), "{message} echoes a name");
    }
}

// ---- A config whose channel counts changed (#72 phase C, Live 1) ----

/// The test device with `rx` RX and `tx` TX channels, named as the test
/// config names its channels (`RX n`, `TX n`), its state file in `dir`.
fn config_sized(dir: &Path, rx: usize, tx: usize) -> DeviceConfig {
    DeviceConfig {
        rx: (1..=rx).map(|n| format!("RX {n}")).collect(),
        tx: (1..=tx).map(|n| format!("TX {n}")).collect(),
        ..config_in(dir)
    }
}

#[test]
fn a_state_follows_a_config_with_more_channels() {
    // Live 1 (#72, 2026-10-26): phase B's state (32 RX, 16 TX) under phase
    // C's config (136 RX, 96 TX) refused the engine's start with exit 2.
    let dir = tempfile::tempdir().unwrap();
    let phase_b = config_in(dir.path());
    let mut state = DeviceState::from_config(&phase_b);
    state.rx[2] = "Return 3".into();
    assert!(state.set_subscription(&phase_b, 4, Some(sub("TX 2", "peer-device"))));
    state.save(&phase_b.state_file).unwrap();

    let phase_c = config_sized(dir.path(), 136, 96);
    let device = Device::load(phase_c.clone()).expect("the device starts on the grown config");
    let grown = &device.state;
    // RX 3's name and RX 5's subscription stay.
    assert_eq!(grown.rx[2], "Return 3");
    assert_eq!(grown.subscription(4), Some(&sub("TX 2", "peer-device")));
    // Every other channel, the new ones too, at the config's name.
    assert_eq!(grown.rx.len(), 136);
    for (i, name) in grown.rx.iter().enumerate().filter(|&(i, _)| i != 2) {
        assert_eq!(name, &phase_c.rx[i], "RX channel {}", i + 1);
    }
    assert_eq!(grown.tx, phase_c.tx);
    // No other subscription; one entry per RX channel.
    assert_eq!(grown.subscriptions.len(), 136);
    assert_eq!(grown.subscriptions.iter().flatten().count(), 1);
    assert_eq!(grown.name, "test-device");
    assert!(grown.problems(&phase_c).is_empty());
}

/// The state file as written, read without fitting it to any config.
fn written(cfg: &DeviceConfig) -> DeviceState {
    toml::from_str(&fs::read_to_string(&cfg.state_file).unwrap()).unwrap()
}

#[test]
fn the_grown_state_is_saved_so_the_next_start_reads_a_matching_file() {
    let dir = tempfile::tempdir().unwrap();
    let phase_b = config_in(dir.path());
    let mut state = DeviceState::from_config(&phase_b);
    state.rx[2] = "Return 3".into();
    state.tx[1] = "Mix 2".into();
    assert!(state.set_subscription(&phase_b, 4, Some(sub("TX 2", "peer-device"))));
    state.save(&phase_b.state_file).unwrap();

    let phase_c = config_sized(dir.path(), 136, 96);
    let grown = DeviceState::load_or_default(&phase_c).unwrap();
    assert_eq!(grown.tx[1], "Mix 2");
    // The file now holds the config's counts, the rename and the
    // subscription in it.
    let file = written(&phase_c);
    assert_eq!((file.rx.len(), file.tx.len()), (136, 96));
    assert_eq!(file.rx[2], "Return 3");
    assert_eq!(file.tx[1], "Mix 2");
    assert_eq!(file.rx[135], "RX 136");
    assert_eq!(file.tx[95], "TX 96");
    assert_eq!(file.subscription(4), Some(&sub("TX 2", "peer-device")));
    // The next start reads it as it is, and writes nothing.
    let saved = fs::read(&phase_c.state_file).unwrap();
    assert_eq!(DeviceState::load_or_default(&phase_c).unwrap(), grown);
    assert_eq!(fs::read(&phase_c.state_file).unwrap(), saved);
    assert_eq!(listing(dir.path()), ["state.toml"]);
}

#[test]
fn a_state_without_subscriptions_grows_without_any() {
    let dir = tempfile::tempdir().unwrap();
    let phase_b = config_in(dir.path());
    DeviceState::from_config(&phase_b)
        .save(&phase_b.state_file)
        .unwrap();
    let phase_c = config_sized(dir.path(), 136, 96);
    let grown = DeviceState::load_or_default(&phase_c).unwrap();
    assert_eq!(grown, DeviceState::from_config(&phase_c));
    assert!(grown.subscriptions.is_empty());
    let text = fs::read_to_string(&phase_c.state_file).unwrap();
    assert!(!text.contains("subscriptions"), "{text}");
}

#[test]
fn a_state_follows_a_config_whose_tx_count_alone_changed() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let mut state = DeviceState::from_config(&cfg);
    assert!(state.set_subscription(&cfg, 4, Some(sub("TX 2", "peer-device"))));
    state.save(&cfg.state_file).unwrap();
    // More TX channels, the same RX ones.
    let more_tx = config_sized(dir.path(), 32, 96);
    let grown = DeviceState::load_or_default(&more_tx).unwrap();
    assert_eq!(grown.tx, more_tx.tx);
    assert_eq!(grown.rx, cfg.rx);
    assert_eq!(grown.subscriptions.len(), 32);
    assert_eq!(grown.subscription(4), Some(&sub("TX 2", "peer-device")));
    assert_eq!(written(&more_tx).tx.len(), 96);

    // A subscription past the RX channels is the file's own fault, refused
    // as before even while the TX count changes.
    let entry = "\n[[subscriptions]]\nrx = 33\ntx_channel = \"zyxqchan\"\n\
                 tx_device = \"zyxqdev\"\n";
    fs::write(&cfg.state_file, format!("{}{entry}", phase_a_state())).unwrap();
    let before = fs::read(&cfg.state_file).unwrap();
    let message = DeviceState::load_or_default(&more_tx)
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("a subscription of RX channel 33, the config has 32 RX channels"),
        "{message}"
    );
    assert!(!message.contains("zyxq"), "{message} echoes a name");
    assert_eq!(fs::read(&cfg.state_file).unwrap(), before);
}

#[test]
fn a_state_is_cut_to_a_config_with_fewer_channels_when_nothing_of_its_own_goes() {
    let dir = tempfile::tempdir().unwrap();
    let wide = config_sized(dir.path(), 40, 20);
    let mut state = DeviceState::from_config(&wide);
    state.rx[2] = "Return 3".into();
    state.tx[15] = "Mix 16".into();
    assert!(state.set_subscription(&wide, 31, Some(sub("TX 2", "peer-device"))));
    state.save(&wide.state_file).unwrap();

    let narrow = config_in(dir.path());
    let cut = DeviceState::load_or_default(&narrow).unwrap();
    assert_eq!(cut.rx.len(), 32);
    assert_eq!(cut.tx.len(), 16);
    assert_eq!(cut.rx[2], "Return 3");
    assert_eq!(cut.tx[15], "Mix 16");
    assert_eq!(cut.subscriptions.len(), 32);
    assert_eq!(cut.subscription(31), Some(&sub("TX 2", "peer-device")));
    // Saved: the file holds the config's counts.
    let file = written(&narrow);
    assert_eq!((file.rx.len(), file.tx.len()), (32, 16));
    assert_eq!(DeviceState::load_or_default(&narrow).unwrap(), cut);

    // In memory too: one subscription entry per RX channel after the cut.
    let mut state = DeviceState::from_config(&wide);
    assert!(state.set_subscription(&wide, 0, Some(sub("TX 1", "peer-device"))));
    assert_eq!(state.subscriptions.len(), 40);
    assert_eq!(
        state.fit(&narrow),
        Ok(Some(Refit {
            rx: (40, 32),
            tx: (20, 16)
        }))
    );
    assert_eq!(state.subscriptions.len(), 32);
    assert_eq!(state.rx, narrow.rx);
    assert_eq!(state.tx, narrow.tx);
    assert!(state.problems(&narrow).is_empty());
}

#[test]
fn a_cut_that_would_drop_a_rename_or_a_subscription_is_refused_by_kind_and_number() {
    let dir = tempfile::tempdir().unwrap();
    let wide = config_sized(dir.path(), 40, 20);
    let narrow = config_in(dir.path());
    let path = narrow.state_file.display().to_string();
    let renamed_rx = "40 RX channels, the config 32: \
                      a renamed RX channel past the config's count (channel 34)";
    let renamed_tx = "20 TX channels, the config 16: \
                      a renamed TX channel past the config's count (channel 18)";
    let subscribed = "40 RX channels, the config 32: \
                      a subscribed RX channel past the config's count (channel 35)";
    type Edit = fn(&mut DeviceState, &DeviceConfig);
    let cases: [(Edit, &[&str]); 4] = [
        (
            |s, _| {
                s.rx[33] = "zyxq 34".into();
                s.rx[37] = "zyxq 38".into();
            },
            &[renamed_rx],
        ),
        (|s, _| s.tx[17] = "zyxq 18".into(), &[renamed_tx]),
        (
            |s, c| assert!(s.set_subscription(c, 34, Some(sub("zyxq", "zyxq-dev")))),
            &[subscribed],
        ),
        (
            |s, c| {
                s.rx[33] = "zyxq 34".into();
                s.tx[17] = "zyxq 18".into();
                assert!(s.set_subscription(c, 34, Some(sub("zyxq", "zyxq-dev"))));
            },
            &[renamed_rx, renamed_tx, subscribed],
        ),
    ];
    for (edit, want) in cases {
        let mut state = DeviceState::from_config(&wide);
        edit(&mut state, &wide);
        state.save(&narrow.state_file).unwrap();
        // With the record the config says which channels it dropped (#726).
        without_the_record(&narrow);
        let before = fs::read(&narrow.state_file).unwrap();
        let err = DeviceState::load_or_default(&narrow).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let message = err.to_string();
        assert_eq!(message, format!("{path}: {}", want.join("; ")));
        assert!(!message.contains("zyxq"), "{message} echoes a name");
        // The file stays as it was.
        assert_eq!(fs::read(&narrow.state_file).unwrap(), before);
        // In memory: refused, nothing changed.
        let kept = state.clone();
        assert_eq!(
            state.fit(&narrow),
            Err(want.iter().map(|w| w.to_string()).collect())
        );
        assert_eq!(state, kept);
    }
}

#[test]
fn a_state_with_the_config_s_counts_is_left_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let mut state = DeviceState::from_config(&cfg);
    state.rx[2] = "Return 3".into();
    assert!(state.set_subscription(&cfg, 4, Some(sub("TX 2", "peer-device"))));
    let kept = state.clone();
    assert_eq!(state.fit(&cfg), Ok(None));
    assert_eq!(state, kept);
    // Loading it writes nothing: a hand-written comment stays.
    state.save(&cfg.state_file).unwrap();
    let text = format!(
        "# zyxq kept\n{}",
        fs::read_to_string(&cfg.state_file).unwrap()
    );
    fs::write(&cfg.state_file, &text).unwrap();
    assert_eq!(DeviceState::load_or_default(&cfg).unwrap(), kept);
    assert_eq!(fs::read_to_string(&cfg.state_file).unwrap(), text);
}

#[test]
fn a_channel_past_the_config_has_its_numbering_as_default_name() {
    let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let rx = names(&["RX 1", "RX 2", "RX 3"]);
    assert_eq!(default_past(&rx, 4).as_deref(), Some("RX 4"));
    assert_eq!(default_past(&rx, 100).as_deref(), Some("RX 100"));
    // Leading zeros keep the digits' width.
    let padded = names(&["001", "002", "003"]);
    assert_eq!(default_past(&padded, 4).as_deref(), Some("004"));
    assert_eq!(default_past(&padded, 1000).as_deref(), Some("1000"));
    let ten: Vec<String> = (1..=10).map(|n| format!("Out {n}")).collect();
    assert_eq!(default_past(&ten, 11).as_deref(), Some("Out 11"));
    // No numbering to carry on: no default is known.
    for list in [
        names(&[]),
        names(&["Kick", "Snare"]),
        names(&["RX 1", "RX 5"]),
        names(&["RX 2"]),
        names(&["99999999999999999999999"]),
    ] {
        assert_eq!(default_past(&list, 9), None, "{list:?}");
        // So a cut there counts as a rename, whatever the name.
        let mut longer = list.clone();
        longer.push("RX 9".into());
        assert_eq!(renamed_past(&longer, &list), Some(list.len() + 1));
    }
    // Defaults only past the count: nothing is renamed; fewer names, none.
    assert_eq!(
        renamed_past(&names(&["RX 1", "RX 2", "RX 3", "RX 4"]), &rx),
        None
    );
    assert_eq!(renamed_past(&names(&["RX 1"]), &rx), None);
    assert_eq!(
        renamed_past(&names(&["RX 1", "RX 2", "RX 3", "RX 4", "RX 6"]), &rx),
        Some(5)
    );
}

/// A log sink for [`logged`].
#[derive(Clone, Default)]
struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl io::Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What `f` logs at INFO or above on this thread, as text.
fn logged(f: impl FnOnce()) -> String {
    let sink = Sink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    crate::test_log::undecided();
    tracing::subscriber::with_default(subscriber, f);
    let bytes = sink.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn a_fitted_state_is_logged_once_by_its_counts_only() {
    let dir = tempfile::tempdir().unwrap();
    let phase_b = config_in(dir.path());
    let mut state = DeviceState::from_config(&phase_b);
    state.rx[2] = "zyxq 3".into();
    assert!(state.set_subscription(&phase_b, 4, Some(sub("zyxq", "zyxq-dev"))));
    state.save(&phase_b.state_file).unwrap();
    let phase_c = config_sized(dir.path(), 136, 96);
    let log = logged(|| {
        DeviceState::load_or_default(&phase_c).unwrap();
    });
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(
        log.contains("rx_before=32 rx_after=136 tx_before=16 tx_after=96"),
        "{log}"
    );
    assert!(!log.contains("zyxq"), "{log} names a name");
    assert!(!log.contains(&dir.path().display().to_string()), "{log}");
    // The next start fits nothing and logs nothing.
    let log = logged(|| {
        DeviceState::load_or_default(&phase_c).unwrap();
    });
    assert_eq!(log, "");
}

#[test]
fn a_per_source_playout_override_is_read_and_checked() {
    let cfg = DeviceConfig::from_toml(&config_with(
        "latency_ns =",
        "latency_ns = 1000000\nplayout_override = { \"mics-01\" = 32 }",
    ))
    .unwrap();
    assert_eq!(cfg.playout_override.get("mics-01"), Some(&32));
    assert!(
        DeviceConfig::from_toml(TEST_DEVICE)
            .unwrap()
            .playout_override
            .is_empty()
    );
    let rule =
        vec!["playout_override: a valid Dante device name and 1 to 65535 samples".to_string()];
    for bad in [
        "{ \"mics-01\" = 0 }",
        "{ \"mics-01\" = 65536 }",
        "{ \"no.dots\" = 32 }",
        "{ \"-bad\" = 32 }",
    ] {
        assert_eq!(
            problems(&config_with(
                "latency_ns =",
                &format!("latency_ns = 1000000\nplayout_override = {bad}")
            )),
            rule,
            "{bad}"
        );
    }
    DeviceConfig::from_toml(&config_with(
        "latency_ns =",
        "latency_ns = 1000000\nplayout_override = { \"mics-01\" = 65535, \"a\" = 1 }",
    ))
    .unwrap();
}

/// dstack #670: the value fits the transmitter's own playout, 96 samples at
/// 1 ms and 96 kHz where it has no override.
#[test]
fn a_per_source_fpp_is_read_and_checked_against_its_playout() {
    let with = |keys: &str| config_with("latency_ns =", &format!("latency_ns = 1000000\n{keys}"));
    let cfg = DeviceConfig::from_toml(&with("rx_fpp_override = { \"mics-01\" = 8 }")).unwrap();
    assert_eq!(cfg.rx_fpp_override.get("mics-01"), Some(&8));
    let none = DeviceConfig::from_toml(TEST_DEVICE).unwrap();
    assert!(none.rx_fpp_override.is_empty());
    for bad in [
        "{ \"mics-01\" = 1 }",
        "{ \"mics-01\" = 33 }",
        "{ \"no.dots\" = 8 }",
    ] {
        assert_eq!(
            problems(&with(&format!("rx_fpp_override = {bad}"))),
            ["rx_fpp_override: a valid Dante device name and 2 to 32 frames"],
            "{bad}"
        );
    }
    let twice = with("rx_fpp_override = { \"card\" = 8, \"Card\" = 16 }");
    assert_eq!(
        problems(&twice),
        ["rx_fpp_override: a device named twice (case aside)"]
    );
    // At 0.25 ms (24 samples), alone and with a playout of its own.
    let too_big = "rx_fpp_override: 25 frames a packet do not fit a playout of 24 samples \
                   (its first frame leaves only after its last)";
    let fits = |keys: &str| {
        let text = config_with("latency_ns =", &format!("latency_ns = 250000\n{keys}"));
        let mut all = problems(&text);
        all.retain(|p| p.starts_with("rx_fpp_override"));
        assert!(all.is_empty() || all == [too_big], "{all:?}");
        all.is_empty()
    };
    assert!(fits("rx_fpp_override = { \"a\" = 24 }"));
    assert!(!fits("rx_fpp_override = { \"a\" = 25 }"));
    assert!(fits(
        "playout_override = { \"A\" = 25 }\nrx_fpp_override = { \"a\" = 25 }"
    ));
    // A playout under the device latency is read at the device's.
    assert!(fits(
        "playout_override = { \"a\" = 7 }\nrx_fpp_override = { \"a\" = 24 }"
    ));
    assert!(!fits(
        "playout_override = { \"a\" = 7 }\nrx_fpp_override = { \"a\" = 25 }"
    ));
}

#[test]
fn the_timing_profile_is_read_low_latency_by_default() {
    assert_eq!(
        DeviceConfig::from_toml(TEST_DEVICE).unwrap().timing,
        TimingProfile::LowLatency
    );
    let normal = DeviceConfig::from_toml(&config_with(
        "latency_ns =",
        "latency_ns = 10000000\nwork_margin = 480\ntiming = \"normal\"",
    ))
    .unwrap();
    assert_eq!(normal.timing, TimingProfile::Normal);
    assert!(
        DeviceConfig::from_toml(&config_with(
            "latency_ns =",
            "latency_ns = 1000000\ntiming = \"fast\"",
        ))
        .is_err()
    );
}

/// dlink (#68): the normal profile wakes without priority, so it needs a
/// latency of 4 ms or more and a pump margin of 2 ms or more.
#[test]
fn the_normal_profile_needs_4_ms_of_latency_and_2_ms_of_pump_margin() {
    let with = |latency: u64, margin: u64| {
        DeviceConfig::from_toml(&config_with(
            "latency_ns =",
            &format!("latency_ns = {latency}\nwork_margin = {margin}\ntiming = \"normal\""),
        ))
    };
    // 96 kHz: 2 ms is 192 samples.
    assert!(with(4_000_000, 192).is_ok());
    let e = with(3_999_999, 192).unwrap_err();
    assert_eq!(
        e.problems,
        vec!["latency_ns: at least 4000000 under timing = \"normal\"".to_string()]
    );
    let e = with(10_000_000, 191).unwrap_err();
    assert_eq!(
        e.problems,
        vec!["work_margin: at least 192 samples (2 ms) under timing = \"normal\"".to_string()]
    );
    // The low-latency profile keeps its own bounds.
    assert!(
        DeviceConfig::from_toml(&config_with(
            "latency_ns =",
            "latency_ns = 1000000\nwork_margin = 96"
        ))
        .is_ok()
    );
}

#[test]
fn the_normal_work_margin_is_half_the_latency_within_the_most() {
    assert_eq!(normal_work_margin(10_000_000, 96_000), 480);
    assert_eq!(normal_work_margin(10_000_000, 48_000), 240);
    assert_eq!(normal_work_margin(1_000_000_000, 96_000), MAX_WORK_MARGIN);
}

#[test]
fn the_ports_and_the_process_id_are_read_the_defaults_when_left_out() {
    let cfg = DeviceConfig::from_toml(TEST_DEVICE).unwrap();
    assert_eq!(
        (cfg.arc_port, cfg.cmc_port, cfg.flows_port, cfg.process_id),
        (4440, 8800, 4455, 0)
    );
    let cfg = DeviceConfig::from_toml(&config_with(
        "latency_ns =",
        "latency_ns = 1000000\narc_port = 4441\ncmc_port = 8801\nflows_port = 4456\nprocess_id = 2",
    ))
    .unwrap();
    assert_eq!(
        (cfg.arc_port, cfg.cmc_port, cfg.flows_port, cfg.process_id),
        (4441, 8801, 4456, 2)
    );
}

/// dstack #676: it can only rise, so TX stays above RX and the pump.
#[test]
fn the_tx_thread_s_priority_is_47_or_the_higher_one_named() {
    let with = |value: &str| {
        config_with(
            "latency_ns =",
            &format!("latency_ns = 1000000\ntx_priority = {value}"),
        )
    };
    let none = DeviceConfig::from_toml(TEST_DEVICE).unwrap();
    assert_eq!((none.tx_priority, none.tx_thread_priority()), (None, 47));
    for good in [47, 61, 98] {
        let cfg = DeviceConfig::from_toml(&with(&good.to_string())).unwrap();
        assert_eq!(cfg.tx_thread_priority(), good);
    }
    for bad in ["46", "99", "0", "-1"] {
        assert_eq!(problems(&with(bad)), ["tx_priority: 47 to 98"], "{bad}");
    }
}

#[test]
fn the_rx_thread_takes_its_own_cpu_when_one_is_named() {
    let cfg = DeviceConfig::from_toml(&config_with(
        "latency_ns =",
        "latency_ns = 1000000\nio_cpu = 2\nrx_cpu = 0",
    ))
    .unwrap();
    assert_eq!((cfg.io_cpu, cfg.rx_cpu), (Some(2), Some(0)));
    assert_eq!(cfg.rx_thread_cpu(), Some(0));
    let alone = DeviceConfig::from_toml(&config_with(
        "latency_ns =",
        "latency_ns = 1000000\nrx_cpu = 1",
    ))
    .unwrap();
    assert_eq!((alone.io_cpu, alone.rx_thread_cpu()), (None, Some(1)));
}

/// The test device under another name, its state file in `dir`.
fn renamed_config(dir: &Path, name: &str) -> DeviceConfig {
    DeviceConfig {
        name: name.to_string(),
        ..config_in(dir)
    }
}

#[test]
fn a_config_rename_wins_over_the_state_and_a_controller_rename_survives() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let mut state = DeviceState::load_or_default(&cfg).unwrap();
    // Our RX 32 on our own TX 16, RX 2 on another device's.
    assert!(state.set_subscription(&cfg, 31, Some(sub("TX 16", "test-device"))));
    assert!(state.set_subscription(&cfg, 1, Some(sub("TX 1", "peer-device"))));
    state.save(&cfg.state_file).unwrap();
    // The operator renames the device in the config (iemmixer, 1.11: the
    // state's name won silently, and the rename needed a restart to find).
    let cfg = renamed_config(dir.path(), "new-name");
    let state = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(state.name, "new-name");
    assert_eq!(state.subscription(31), Some(&sub("TX 16", "new-name")));
    assert_eq!(state.subscription(1), Some(&sub("TX 1", "peer-device")));
    // Saved at once: the file names the new name.
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(text.contains("\"new-name\""), "{text}");
    assert!(!text.contains("\"test-device\""), "{text}");
    // Dante Controller renames it: the config unchanged, the rename stays
    // across restarts.
    let mut state = state;
    state.name = "dc-name".into();
    state.save(&cfg.state_file).unwrap();
    for _ in 0..2 {
        assert_eq!(DeviceState::load_or_default(&cfg).unwrap().name, "dc-name");
    }
    // The config renamed again wins over the Controller's name.
    let cfg = renamed_config(dir.path(), "third-name");
    assert_eq!(
        DeviceState::load_or_default(&cfg).unwrap().name,
        "third-name"
    );
}

#[test]
fn an_older_state_file_keeps_its_name_until_the_config_changes() {
    let dir = tempfile::tempdir().unwrap();
    // A state written before the state knew the config's name, under a
    // config that names the device otherwise: the origin of the state's
    // name is unknown, so it stays (with a warning).
    fs::write(dir.path().join("state.toml"), phase_a_state()).unwrap();
    let cfg = renamed_config(dir.path(), "other-name");
    for _ in 0..2 {
        let state = DeviceState::load_or_default(&cfg).unwrap();
        assert_eq!(state.name, "test-device");
        assert_eq!(state.rx[31], "Return 32", "the rest of the state kept");
    }
    // From then on, a config rename is seen.
    let cfg = renamed_config(dir.path(), "third-name");
    assert_eq!(
        DeviceState::load_or_default(&cfg).unwrap().name,
        "third-name"
    );
}

#[test]
fn the_device_name_at_start_is_logged_only_when_it_is_not_the_configs() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    // A state under the config's name logs nothing.
    let mut state = DeviceState::from_config(&cfg);
    assert!(state.set_subscription(&cfg, 31, Some(sub("TX 16", "test-device"))));
    state.save(&cfg.state_file).unwrap();
    let log = logged(|| assert_eq!(DeviceState::load_or_default(&cfg).unwrap(), state));
    assert_eq!(log, "");
    // A config rename: one info line with the names and the moved count.
    let renamed = renamed_config(dir.path(), "new-name");
    let log = logged(|| {
        DeviceState::load_or_default(&renamed).unwrap();
    });
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains(" INFO "), "{log}");
    assert!(log.contains("the config renamed the device"), "{log}");
    assert!(
        log.contains("old=test-device name=new-name own_subscriptions=1"),
        "{log}"
    );
    // Dante Controller's rename under that config: one info line a start.
    let mut state = DeviceState::load_or_default(&renamed).unwrap();
    state.rename("dc-name");
    state.save(&renamed.state_file).unwrap();
    for _ in 0..2 {
        let log = logged(|| {
            DeviceState::load_or_default(&renamed).unwrap();
        });
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains(" INFO "), "{log}");
        assert!(log.contains("name=dc-name config_name=new-name"), "{log}");
        assert!(log.contains("Dante Controller gave it"), "{log}");
    }
    // An older file under the config's name: nothing logged, the config's
    // name recorded.
    fs::write(&cfg.state_file, phase_a_state()).unwrap();
    let log = logged(|| {
        DeviceState::load_or_default(&cfg).unwrap();
    });
    assert_eq!(log, "");
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(text.contains("config_name = \"test-device\""), "{text}");
    // An older file under another config name: a warning naming both.
    fs::write(&cfg.state_file, phase_a_state()).unwrap();
    let log = logged(|| {
        DeviceState::load_or_default(&renamed).unwrap();
    });
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains(" WARN "), "{log}");
    assert!(
        log.contains("name=test-device config_name=new-name"),
        "{log}"
    );
    assert!(log.contains("keeps the state file's name"), "{log}");
}

#[test]
fn a_rename_moves_only_our_own_subscriptions() {
    let cfg = config();
    let mut state = DeviceState::from_config(&cfg);
    assert!(state.set_subscription(&cfg, 0, Some(sub("TX 1", "TEST-device"))));
    assert!(state.set_subscription(&cfg, 1, Some(sub("TX 1", "peer-device"))));
    assert!(state.set_subscription(&cfg, 5, Some(sub("TX 2", "test-device"))));
    assert_eq!(state.rename("new-name"), [0, 5]);
    assert_eq!(state.name, "new-name");
    assert_eq!(state.subscription(0), Some(&sub("TX 1", "new-name")));
    assert_eq!(state.subscription(1), Some(&sub("TX 1", "peer-device")));
    assert_eq!(state.subscription(5), Some(&sub("TX 2", "new-name")));
    assert_eq!(state.config_name, "test-device", "a rename is no config's");
}

/// The test config with `extra` lines added before `state_file`.
fn config_plus(extra: &str) -> String {
    config_with(
        "state_file =",
        &format!("{extra}\nstate_file = \"state.toml\""),
    )
}

#[test]
fn the_rx_port_base_is_read_and_bounded() {
    assert_eq!(config().rx_port_base, None, "the OS chooses when left out");
    let cfg = DeviceConfig::from_toml(&config_plus("rx_port_base = 47000")).unwrap();
    assert_eq!(cfg.rx_port_base, Some(47_000));
    // The edges: 1024, and the last base whose 32 ports end at 65535.
    for ok in [1024, 65_504] {
        let text = config_plus(&format!("rx_port_base = {ok}"));
        assert_eq!(
            DeviceConfig::from_toml(&text).unwrap().rx_port_base,
            Some(ok)
        );
    }
    for bad in [
        "rx_port_base = 1023".to_string(),
        "rx_port_base = 65505".to_string(),
        // The range would hold the ARC port (4440), the CMC port (8800) or
        // the flow-control port (4455), each at a range edge.
        "rx_port_base = 4409".to_string(),
        "rx_port_base = 4440".to_string(),
        "rx_port_base = 8769".to_string(),
        "rx_port_base = 4455".to_string(),
        "rx_port_base = 47000\narc_port = 47031".to_string(),
    ] {
        let got = problems(&config_plus(&bad));
        assert!(
            got.iter()
                .any(|p| p.starts_with("rx_port_base: 1024 to 65504")),
            "{bad}: {got:?}"
        );
    }
    // Just clear of the ARC port on both sides.
    for ok in [4408, 4441 + 32] {
        let text = config_plus(&format!("rx_port_base = {ok}"));
        assert!(DeviceConfig::from_toml(&text).is_ok(), "{ok}");
    }
}

#[test]
fn the_tx_port_base_is_read_and_bounded() {
    assert_eq!(config().tx_port_base, None, "the OS chooses when left out");
    let cfg = DeviceConfig::from_toml(&config_plus("tx_port_base = 31000")).unwrap();
    assert_eq!(cfg.tx_port_base, Some(31_000));
    let refused = |extra: &str| {
        DeviceConfig::from_toml(&config_plus(extra)).is_err_and(|e| {
            e.problems
                .iter()
                .any(|p| p.starts_with("tx_port_base: 1024 to 65504"))
        })
    };
    for bad in [
        "tx_port_base = 1023",
        "tx_port_base = 65505",
        // Every slot's ARC (4440-4471), flow-control (4455-4486) and CMC
        // (8800-8831) ports, each at a range edge.
        "tx_port_base = 4409",
        "tx_port_base = 4486",
        "tx_port_base = 8769",
        "tx_port_base = 8831",
        // The RX flow ports, at both edges.
        "rx_port_base = 47000\ntx_port_base = 46969",
        "rx_port_base = 47000\ntx_port_base = 47031",
        "rx_port_base = 47000\ntx_port_base = 47000",
        // The device's own control ports, set outside the slot ranges.
        "tx_port_base = 47000\narc_port = 47031",
        "tx_port_base = 47000\ncmc_port = 47000",
        "tx_port_base = 47000\nflows_port = 47015",
        // mDNS and the info ports, at the edges.
        "tx_port_base = 5322",
        "tx_port_base = 5353",
        "tx_port_base = 8669",
        "tx_port_base = 8708",
    ] {
        assert!(refused(bad), "{bad}: {:?}", problems(&config_plus(bad)));
    }
    for ok in [
        "tx_port_base = 1024",
        "tx_port_base = 65504",
        "tx_port_base = 4408",
        "tx_port_base = 4487",
        "tx_port_base = 8768",
        "tx_port_base = 8832",
        "rx_port_base = 47000\ntx_port_base = 46968",
        "rx_port_base = 47000\ntx_port_base = 47032",
        "tx_port_base = 47000\narc_port = 47032",
        "tx_port_base = 47000\ncmc_port = 46999",
        "tx_port_base = 5321",
        "tx_port_base = 5354",
        "tx_port_base = 8668",
        "tx_port_base = 8709",
    ] {
        assert!(!refused(ok), "{ok}");
        assert!(DeviceConfig::from_toml(&config_plus(ok)).is_ok(), "{ok}");
    }
    // The line names what the range overlaps.
    for (extra, clash) in [
        ("tx_port_base = 1023", "; out of range"),
        ("tx_port_base = 65505", "; out of range"),
        (
            "tx_port_base = 4409",
            "; 4409-4440 overlaps every slot's ARC ports (4440-4471)",
        ),
        (
            "tx_port_base = 4472",
            "; 4472-4503 overlaps every slot's flow-control ports (4455-4486)",
        ),
        (
            "tx_port_base = 8831",
            "; 8831-8862 overlaps every slot's CMC ports (8800-8831)",
        ),
        (
            "tx_port_base = 47000\narc_port = 47031",
            "; 47000-47031 overlaps the device's ARC port (47031-47031)",
        ),
        (
            "tx_port_base = 47000\ncmc_port = 47000",
            "overlaps the device's CMC port (47000-47000)",
        ),
        (
            "tx_port_base = 47000\nflows_port = 47015",
            "overlaps the device's flow-control port (47015-47015)",
        ),
        ("tx_port_base = 5353", "overlaps mDNS (5353-5353)"),
        (
            "tx_port_base = 8669",
            "overlaps the info request port (8700-8700)",
        ),
        (
            "tx_port_base = 8708",
            "overlaps the heartbeat port (8708-8708)",
        ),
        (
            "rx_port_base = 47000\ntx_port_base = 47031",
            "; 47031-47062 overlaps rx_port_base's ports (47000-47031)",
        ),
        // An RX base past 65535 still has its ports up to 65535.
        (
            "rx_port_base = 65510\ntx_port_base = 65500",
            "overlaps rx_port_base's ports (65510-65535)",
        ),
    ] {
        let got = problems(&config_plus(extra));
        assert!(
            got.iter()
                .any(|p| p.starts_with("tx_port_base: ") && p.ends_with(clash)),
            "{extra}: {got:?}"
        );
    }
}

fn declared(rx: usize, tx_channel: &str, tx_device: &str) -> Declared {
    Declared {
        rx,
        tx_channel: tx_channel.to_string(),
        tx_device: tx_device.to_string(),
    }
}

/// An app declares its RX subscriptions (intercom#5): a fresh state takes
/// them, a channel with a saved subscription (Dante Controller's) keeps
/// it, and the declared ones are not written into the file.
#[test]
fn declared_subscriptions_fill_only_channels_the_state_does_not_hold() {
    let text = format!(
        "{TEST_DEVICE}\n[[subscribe]]\nrx = 1\ntx_channel = \"Master\"\ntx_device = \"peer-device\"\n\
         [[subscribe]]\nrx = 3\ntx_channel = \"Click\"\ntx_device = \"peer-device\"\n"
    );
    let parsed = DeviceConfig::from_toml(&text).unwrap();
    assert_eq!(
        parsed.subscribe,
        [
            declared(1, "Master", "peer-device"),
            declared(3, "Click", "peer-device")
        ]
    );
    let dir = tempfile::tempdir().unwrap();
    let cfg = DeviceConfig {
        state_file: dir.path().join("state.toml"),
        ..parsed
    };
    // No state file: both declared, nothing written.
    let fresh = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(fresh.subscription(0), Some(&sub("Master", "peer-device")));
    assert_eq!(fresh.subscription(2), Some(&sub("Click", "peer-device")));
    assert_eq!(fresh.subscription(1), None);
    assert_eq!(fresh.subscriptions.len(), cfg.rx.len());
    assert!(!cfg.state_file.exists());
    // Dante Controller moved RX 1 elsewhere; the file holds only that.
    let mut saved = DeviceState::from_config(&cfg);
    assert!(saved.set_subscription(&cfg, 0, Some(sub("TX 9", "other-device"))));
    saved.save(&cfg.state_file).unwrap();
    let before = fs::read_to_string(&cfg.state_file).unwrap();
    let back = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(back.subscription(0), Some(&sub("TX 9", "other-device")));
    assert_eq!(back.subscription(2), Some(&sub("Click", "peer-device")));
    assert_eq!(fs::read_to_string(&cfg.state_file).unwrap(), before);
    // The device starts with them.
    let device = Device::load(cfg.clone()).unwrap();
    assert_eq!(device.state, back);
}

#[test]
fn declare_reports_the_channels_it_set_and_sets_nothing_held() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DeviceConfig {
        subscribe: vec![declared(2, "Master", "peer-device")],
        ..config_in(dir.path())
    };
    let mut state = DeviceState::from_config(&cfg);
    assert_eq!(state.declare(&cfg), [1]);
    assert_eq!(state.declare(&cfg), Vec::<usize>::new());
    assert_eq!(state.subscription(1), Some(&sub("Master", "peer-device")));
}

#[test]
fn a_declared_subscription_is_checked_with_the_config() {
    let base = config();
    let last = base.rx.len();
    for (subs, want) in [
        (
            vec![declared(0, "Master", "peer-device")],
            format!("subscribe: rx 0 is not an RX channel (1 to {last})"),
        ),
        (
            vec![declared(last + 1, "Master", "peer-device")],
            format!(
                "subscribe: rx {} is not an RX channel (1 to {last})",
                last + 1
            ),
        ),
        (
            vec![
                declared(2, "Master", "peer-device"),
                declared(2, "Click", "peer-device"),
            ],
            "subscribe: rx 2 twice".to_string(),
        ),
        (
            vec![declared(2, "Mas=ter", "peer-device")],
            "subscribe: rx 2: a valid Dante channel and device name".to_string(),
        ),
        (
            vec![declared(2, "Master", "-bad")],
            "subscribe: rx 2: a valid Dante channel and device name".to_string(),
        ),
    ] {
        let cfg = DeviceConfig {
            subscribe: subs,
            ..base.clone()
        };
        assert_eq!(cfg.problems(), [want]);
    }
    let ok = DeviceConfig {
        subscribe: vec![declared(last, "Master", "peer-device")],
        ..base
    };
    assert!(ok.problems().is_empty());
}

/// A config built past its checks (a channel beyond the state's) sets
/// nothing and does not panic.
#[test]
fn declare_skips_a_channel_the_state_does_not_have() {
    let dir = tempfile::tempdir().unwrap();
    let base = config_in(dir.path());
    let last = base.rx.len();
    let cfg = DeviceConfig {
        subscribe: vec![
            declared(last + 1, "Master", "peer-device"),
            declared(0, "Click", "peer-device"),
        ],
        ..base
    };
    let mut state = DeviceState::from_config(&cfg);
    assert_eq!(state.declare(&cfg), Vec::<usize>::new());
    assert!(state.subscriptions.iter().all(Option::is_none));
}

/// intercom's report (v0.5.11): a save after any other change wrote the
/// declared subscriptions into the file, so a later edit of the config's
/// declaration never reached the channel. A declared subscription stays
/// out of the file until Dante Controller changes that channel.
#[test]
fn a_save_keeps_declared_subscriptions_out_of_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DeviceConfig {
        subscribe: vec![declared(1, "Master", "peer-device")],
        ..config_in(dir.path())
    };
    let mut state = DeviceState::load_or_default(&cfg).unwrap();
    assert_eq!(state.subscription(0), Some(&sub("Master", "peer-device")));
    // Dante Controller subscribes RX 2; the state is saved.
    assert!(state.set_subscription(&cfg, 1, Some(sub("TX 3", "other-device"))));
    state.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert_eq!(text.matches("[[subscriptions]]").count(), 1, "{text}");
    assert!(!text.contains("Master"), "{text}");
    // The config now declares another source for RX 1: it reaches it.
    let edited = DeviceConfig {
        subscribe: vec![declared(1, "Click", "peer-device")],
        ..cfg.clone()
    };
    let back = DeviceState::load_or_default(&edited).unwrap();
    assert_eq!(back.subscription(0), Some(&sub("Click", "peer-device")));
    assert_eq!(back.subscription(1), Some(&sub("TX 3", "other-device")));
    // Dante Controller changes RX 1 itself: now it is saved and wins.
    let mut state = back;
    assert!(state.set_subscription(&edited, 0, Some(sub("TX 4", "other-device"))));
    state.save(&cfg.state_file).unwrap();
    let back = DeviceState::load_or_default(&edited).unwrap();
    assert_eq!(back.subscription(0), Some(&sub("TX 4", "other-device")));
}

#[test]
fn flow_slots_default_to_every_slot_and_are_checked() {
    assert_eq!(config().flow_slots, crate::media::rx::MAX_FLOWS);
    let four = DeviceConfig::from_toml(&format!("flow_slots = 4\n{TEST_DEVICE}")).unwrap();
    assert_eq!(four.flow_slots, 4);
    for n in [0, crate::media::rx::MAX_FLOWS + 1] {
        let cfg = DeviceConfig {
            flow_slots: n,
            ..config()
        };
        assert_eq!(cfg.problems(), ["flow_slots: 1 to 32"]);
    }
}

/// dstack #305: the TEST clock's skew, a number (an integer too), off when
/// left out, refused past ±1000 ppm.
#[test]
fn the_test_clock_skew_is_taken_and_checked() {
    use crate::clock::TestClockPpm;
    assert_eq!(config().test_clock_ppm, None);
    for (text, ppm) in [("6", 6.0), ("-6.5", -6.5), ("1000", 1000.0)] {
        let cfg = DeviceConfig::from_toml(&format!("test_clock_ppm = {text}\n{TEST_DEVICE}"))
            .unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(cfg.test_clock_ppm, Some(TestClockPpm(ppm)), "{text}");
    }
    let e = DeviceConfig::from_toml(&format!("test_clock_ppm = 1000.5\n{TEST_DEVICE}"))
        .expect_err("past 1000 ppm");
    assert_eq!(e.problems, ["test_clock_ppm: a number from -1000 to 1000"]);
}

#[test]
fn the_spin_tail_is_taken_and_checked() {
    let text = format!("{TEST_DEVICE}\nspin_tail_ns = 200000\n");
    assert_eq!(
        DeviceConfig::from_toml(&text).unwrap().spin_tail_ns,
        Some(200_000)
    );
    assert_eq!(
        DeviceConfig::from_toml(TEST_DEVICE).unwrap().spin_tail_ns,
        None
    );
    let longest = format!("{TEST_DEVICE}\nspin_tail_ns = 50000000\n");
    assert_eq!(
        DeviceConfig::from_toml(&longest).unwrap().spin_tail_ns,
        Some(50_000_000)
    );
    let too_long = format!("{TEST_DEVICE}\nspin_tail_ns = 50000001\n");
    let problems = DeviceConfig::from_toml(&too_long).unwrap_err().problems;
    assert!(
        problems.contains(&"spin_tail_ns: 0 to 50000000".to_string()),
        "{problems:?}"
    );
}

/// The bounded escape (dstack #1) is off unless set, and its period is
/// 100 ms to 10 s, both ends included.
#[test]
fn the_spin_escape_is_off_by_default_taken_and_checked() {
    assert_eq!(
        DeviceConfig::from_toml(TEST_DEVICE).unwrap().spin_escape_ms,
        None
    );
    for ms in [100, 1_000, 10_000] {
        let text = format!("{TEST_DEVICE}\nspin_escape_ms = {ms}\n");
        assert_eq!(
            DeviceConfig::from_toml(&text).unwrap().spin_escape_ms,
            Some(ms)
        );
    }
    for ms in [0, 99, 10_001] {
        let text = format!("{TEST_DEVICE}\nspin_escape_ms = {ms}\n");
        let problems = DeviceConfig::from_toml(&text).unwrap_err().problems;
        assert_eq!(problems, ["spin_escape_ms: 100 to 10000"], "{ms}");
    }
}

/// The #351 no-yield tail is opt-in (the ROZHODNUTÉ of 17.11.2026): off
/// when left out (the v0.6.157 wait), on only when set true.
#[test]
fn the_no_yield_tail_is_off_by_default_and_taken() {
    assert!(
        !DeviceConfig::from_toml(TEST_DEVICE)
            .unwrap()
            .spin_no_yield_tail
    );
    for on in [true, false] {
        let text = format!("{TEST_DEVICE}\nspin_no_yield_tail = {on}\n");
        assert_eq!(
            DeviceConfig::from_toml(&text).unwrap().spin_no_yield_tail,
            on
        );
    }
    let text = format!("{TEST_DEVICE}\nspin_no_yield_tail = 1\n");
    assert!(
        DeviceConfig::from_toml(&text).is_err(),
        "a number is no switch"
    );
}

/// The #444 trial switch is gone (the Windows daemon is bound to the
/// address by default since #444's last step): a config that still names
/// it is refused as an unknown key, never taken silently.
#[test]
fn the_mdns_bind_address_trial_switch_is_gone() {
    let text = format!("{TEST_DEVICE}\nmdns_bind_address = true\n");
    let e = DeviceConfig::from_toml(&text)
        .expect_err("an unknown key")
        .to_string();
    // The unknown key itself is redacted (no longer in `CONFIG_KEYS`).
    assert!(e.contains("unknown field"), "{e}");
    assert!(!e.contains("mdns_bind_address"), "{e}");
}

/// obs's review of v0.6.26: Windows pins a thread only within the first
/// processor group (64 CPUs), so a config that names a CPU from 64 on
/// passed the check there and was then never pinned. The limit is the
/// OS's: 64 on Windows, `MAX_CPU` elsewhere.
#[test]
fn the_cpu_limit_is_the_oss_own() {
    use crate::clock::Os;
    assert_eq!(max_cpu_for(Os::Windows), 64);
    assert_eq!(max_cpu_for(Os::Other), MAX_CPU);
}

/// dstack #196: the minimum a device states (ARC 0x8306) is a latency its
/// own write accepts; dtray offered 0.25 ms and the test device refused it
/// (its TX floor: tx_fpp_max frames + tx_margin_ns + the send slack).
#[test]
fn the_stated_minimum_latency_is_one_the_device_accepts() {
    let cfg = config();
    let (min, max) = cfg.latency_range();
    assert!(
        cfg.with_latency(min).is_ok(),
        "min {min} refused: {:?}",
        cfg.with_latency(min)
    );
    assert!(cfg.with_latency(max).is_ok());
    // With tx_latency_ns set the channels advertise that, not latency_ns:
    // the profile's floor is the minimum and a write there holds.
    let fixed_tx = DeviceConfig {
        tx_latency_ns: Some(1_000_000),
        ..config()
    };
    let (fixed_min, _) = fixed_tx.latency_range();
    assert!(fixed_tx.with_latency(fixed_min).is_ok());
    assert!(fixed_min < min);
}

/// dstack #524: `resend_serve` left out serves
/// (`ports::resend_serving`); a `resend_port` under 1024 or inside the
/// flow range is refused.
#[test]
fn the_resend_keys_default_to_serving_and_check_the_port() {
    let cfg = config();
    assert_eq!(cfg.resend_serve, None, "left out: it serves");
    assert_eq!(cfg.resend_port, None);
    let set = DeviceConfig::from_toml(&format!(
        "resend_serve = false\nresend_port = 40000\n{TEST_DEVICE}"
    ))
    .unwrap();
    assert_eq!(set.resend_serve, Some(false));
    assert_eq!(set.resend_port, Some(40_000));
    for (port, problems) in [
        (0, vec!["resend_port: 1024 to 65535"]),
        (1023, vec!["resend_port: 1024 to 65535"]),
        (1024, vec![]),
        (29_799, vec![]),
        (
            29_800,
            vec!["resend_port: outside the dstack flow range 29800-31847"],
        ),
        (
            31_847,
            vec!["resend_port: outside the dstack flow range 29800-31847"],
        ),
        (31_848, vec![]),
        (65_535, vec![]),
    ] {
        let cfg = DeviceConfig {
            resend_port: Some(port),
            ..config()
        };
        assert_eq!(cfg.problems(), problems, "port {port}");
    }
}

/// dstack #524: every link is on unless switched off, so the state keeps
/// the exceptions only, over a restart, as `!<source>` under the key an
/// older dstack accepts (`resend_from`: an unknown key would stop it from
/// starting after a rollback); a state with none writes no key.
#[test]
fn the_links_switched_off_survive_a_restart_and_none_write_no_key() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    fs::write(&cfg.state_file, phase_a_state()).unwrap();
    let state = DeviceState::load_or_default(&cfg).unwrap();
    state.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(!text.contains("resend"), "{text}");
    let off = "resend_from = [\"!program-sender\"]";
    fs::write(&cfg.state_file, format!("{}{off}\n", phase_a_state())).unwrap();
    let state = DeviceState::load_or_default(&cfg).expect("a file with the key loads");
    assert_eq!(state.resend_off, ["program-sender"]);
    state.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(text.contains(off) && !text.contains("resend_off"), "{text}");
    assert_eq!(DeviceState::load_or_default(&cfg).unwrap(), state);
}

/// dstack #524: a file of v0.6.264 to v0.6.312 names the links it had on
/// (`resend_from`): it still loads, and what it named is not written again
/// (it is on anyway); a mixed file keeps the switched-off names only.
#[test]
fn an_old_state_s_resend_from_loads_and_is_not_written_again() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_in(dir.path());
    let old = format!("{}resend_from = [\"program-sender\"]\n", phase_a_state());
    fs::write(&cfg.state_file, old).unwrap();
    let state = DeviceState::load_or_default(&cfg).expect("an old file loads");
    assert!(state.resend_off.is_empty(), "what it named is on");
    state.save(&cfg.state_file).unwrap();
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(!text.contains("resend"), "{text}");
    let mixed = format!(
        "{}resend_from = [\"program-sender\", \"!mixer\"]\n",
        phase_a_state()
    );
    fs::write(&cfg.state_file, mixed).unwrap();
    let state = DeviceState::load_or_default(&cfg).expect("a mixed file loads");
    assert_eq!(state.resend_off, ["mixer"]);
}

/// The test device with these RX and TX channels, its state file in `dir`.
fn config_named(dir: &Path, rx: &[&str], tx: &[&str]) -> DeviceConfig {
    DeviceConfig {
        rx: rx.iter().map(ToString::to_string).collect(),
        tx: tx.iter().map(ToString::to_string).collect(),
        ..config_in(dir)
    }
}

/// Loads `old`'s state, has `change` on it and saves it.
fn saved_state(old: &DeviceConfig, change: impl FnOnce(&mut DeviceState)) {
    let mut state = DeviceState::load_or_default(old).unwrap();
    change(&mut state);
    state.save(&old.state_file).unwrap();
}

/// The state file without what the versions before 1.5.3 do not write.
fn without_the_record(cfg: &DeviceConfig) {
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    let old: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    assert_ne!(old.len(), text.lines().count(), "no record in {text}");
    fs::write(&cfg.state_file, old.join("\n")).unwrap();
}

#[test]
fn a_channel_the_config_renames_takes_the_new_name_and_keeps_its_subscription() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(dir.path(), &["Voc L", "Voc R", "Band"], &["Out", "Click"]);
    saved_state(&old, |s| {
        assert!(s.set_subscription(&old, 0, Some(sub("TX 1", "peer-device"))));
        // Dante Controller's names, under a config that stays as it is.
        s.rx[2] = "DC Band".into();
        s.tx[1] = "DC Click".into();
    });
    // The config renames RX 1 and TX 1 and gives RX 1's old name to a new one.
    let new = config_named(
        dir.path(),
        &["Song L", "Voc R", "Band", "Voc L"],
        &["Main", "Click"],
    );
    let log = logged(|| {
        let state = DeviceState::load_or_default(&new).unwrap();
        assert_eq!(state.rx, ["Song L", "Voc R", "DC Band", "Voc L"]);
        assert_eq!(state.tx, ["Main", "DC Click"]);
        assert_eq!(state.subscription(0), Some(&sub("TX 1", "peer-device")));
        assert_eq!(state.subscription(3), None);
    });
    assert!(
        log.contains("the config renamed channels (saved) rx=[1] tx=[1]"),
        "{log}"
    );
    for name in ["Song", "Voc", "Band", "Main", "Click"] {
        assert!(!log.contains(name), "{log} holds a name");
    }
    // Saved, and the next start changes nothing.
    let saved = fs::read(&new.state_file).unwrap();
    let state = DeviceState::load_or_default(&new).unwrap();
    assert_eq!(state.rx, ["Song L", "Voc R", "DC Band", "Voc L"]);
    assert_eq!(fs::read(&new.state_file).unwrap(), saved);
    // A new config name wins over Dante Controller's, as the device's does.
    let third = config_named(
        dir.path(),
        &["Song L", "Voc R", "Drums", "Voc L"],
        &["Main", "Click"],
    );
    let state = DeviceState::load_or_default(&third).unwrap();
    assert_eq!(state.rx, ["Song L", "Voc R", "Drums", "Voc L"]);
    assert_eq!(state.tx, ["Main", "DC Click"]);
}

#[test]
fn a_file_without_the_record_keeps_its_names_but_the_device_starts() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(dir.path(), &["A", "B", "C"], &["Out"]);
    saved_state(&old, |s| {
        assert!(s.set_subscription(&old, 0, Some(sub("TX 1", "peer-device"))));
    });
    without_the_record(&old);
    // wall-songs, 29.12.2026: two names given to others and used again for
    // new channels. C has another name too, which nothing else needs.
    let new = config_named(dir.path(), &["X", "Y", "Z", "A", "b"], &["Out"]);
    let state = DeviceState::load_or_default(&new).unwrap();
    assert_eq!(state.rx, ["X", "Y", "C", "A", "b"]);
    assert_eq!(state.subscription(0), Some(&sub("TX 1", "peer-device")));
    assert_eq!(DeviceState::load_or_default(&new).unwrap(), state);
    // The names are recorded now: the next change is followed.
    let next = config_named(dir.path(), &["X", "Y", "Z2", "A", "b"], &["Out"]);
    assert_eq!(
        DeviceState::load_or_default(&next).unwrap().rx,
        ["X", "Y", "Z2", "A", "b"]
    );
}

#[test]
fn a_kept_name_gives_way_to_a_channel_the_config_names_so() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(dir.path(), &["A", "B"], &["Out", "Click"]);
    saved_state(&old, |s| {
        s.rx[0] = "Pad".into();
        s.tx[0] = "Aux".into();
    });
    // A new RX and a new TX channel need the names Dante Controller gave.
    let new = config_named(dir.path(), &["A", "B", "pad"], &["Out", "Click", "Aux"]);
    let log = logged(|| {
        let state = DeviceState::load_or_default(&new).unwrap();
        assert_eq!(state.rx, ["A", "B", "pad"]);
        assert_eq!(state.tx, ["Out", "Click", "Aux"]);
    });
    assert!(
        log.contains(" WARN ") && log.contains("rx=[1] tx=[1]"),
        "{log}"
    );
    assert!(!log.contains("Pad") && !log.contains("Aux"), "{log}");
    // Two names swapped in Dante Controller clash with nothing: they stay.
    saved_state(&new, |s| s.rx.swap(0, 1));
    let more = config_named(
        dir.path(),
        &["A", "B", "pad", "D"],
        &["Out", "Click", "Aux"],
    );
    let state = DeviceState::load_or_default(&more).unwrap();
    assert_eq!(state.rx, ["B", "A", "pad", "D"]);
}

#[test]
fn channels_at_the_config_s_own_names_are_cut_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(dir.path(), &["Voc", "Band", "Pad", "Click"], &["Out"]);
    saved_state(&old, |_| {});
    let new = config_named(dir.path(), &["Voc", "Band"], &["Out"]);
    assert_eq!(
        DeviceState::load_or_default(&new).unwrap().rx,
        ["Voc", "Band"]
    );
    // One Dante Controller renamed goes too: the record says the config took
    // it out (#726). A file without the record does not, and is refused.
    let old = config_named(dir.path(), &["Voc", "Band", "Pad"], &["Out"]);
    saved_state(&old, |s| s.rx[2] = "DC Pad".into());
    let kept = fs::read(&old.state_file).unwrap();
    let log = logged(|| {
        let state = DeviceState::load_or_default(&new).unwrap();
        assert_eq!(state.rx, ["Voc", "Band"]);
    });
    assert!(
        log.contains(" WARN ") && log.contains("rx=[3] tx=[]"),
        "{log}"
    );
    fs::write(&old.state_file, kept).unwrap();
    without_the_record(&old);
    let message = DeviceState::load_or_default(&new).unwrap_err().to_string();
    assert!(message.contains("(channel 3)"), "{message}");
}

#[test]
fn a_version_before_the_record_reads_the_state_file() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_named(dir.path(), &["A # \"x\"", "B"], &["Out"]);
    saved_state(&cfg, |_| {});
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    // The keys it knows (it refuses any other), the record in comments.
    let table: toml::Table = toml::from_str(&text).unwrap();
    let keys: Vec<&str> = table.keys().map(String::as_str).collect();
    assert_eq!(keys, ["config_name", "name", "rx", "tx"], "{text}");
    assert!(text.lines().any(|l| l.starts_with("#@ ")), "{text}");
    // A record nobody can read counts as none.
    let broken = text.replace("#@ rx = [", "#@ rx = ");
    assert_ne!(broken, text);
    fs::write(&cfg.state_file, broken).unwrap();
    let new = config_named(dir.path(), &["A2", "B"], &["Out"]);
    assert_eq!(DeviceState::load_or_default(&new).unwrap().rx[1], "B");
    assert_eq!(
        DeviceState::load_or_default(&new).unwrap().rx[0],
        "A # \"x\""
    );
}

/// dstack #726 (smixer): a state file whose channels a controller
/// subscribed, each to a source of its own.
fn patched(cfg: &DeviceConfig) {
    saved_state(cfg, |s| {
        for rx in 0..cfg.rx.len() {
            let source = format!("TX {}", rx + 1);
            assert!(s.set_subscription(cfg, rx, Some(sub(&source, "peer-device"))));
        }
    });
}

/// Loads `cfg`: each RX channel's name and source (`-` for none), then
/// the same again from the file it saved.
fn sources(cfg: &DeviceConfig) -> Vec<String> {
    let read = || {
        let state = DeviceState::load_or_default(cfg).unwrap();
        assert!(state.problems(cfg).is_empty());
        (state.rx.iter().enumerate())
            .map(|(rx, name)| {
                let from = state.subscription(rx).map_or("-", |s| &s.tx_channel);
                format!("{name}={}", from.trim_start_matches("TX "))
            })
            .collect::<Vec<_>>()
    };
    let first = read();
    assert_eq!(read(), first, "the saved file gives another state");
    first
}

#[test]
fn each_channel_keeps_its_own_subscription_when_the_config_s_list_changes() {
    let old = ["One", "Gone", "Three", "Four"];
    let cases: [(&[&str], &[&str]); 9] = [
        // Taken out of the middle, put into it, both, at the ends.
        (&["One", "Three", "Four"], &["One=1", "Three=3", "Four=4"]),
        (
            &["One", "Gone", "New", "Three", "Four"],
            &["One=1", "Gone=2", "New=-", "Three=3", "Four=4"],
        ),
        (
            &["One", "Three", "Four", "New"],
            &["One=1", "Three=3", "Four=4", "New=-"],
        ),
        (
            &["New", "One", "Gone", "Three", "Four"],
            &["New=-", "One=1", "Gone=2", "Three=3", "Four=4"],
        ),
        (&["One", "Gone", "Three"], &["One=1", "Gone=2", "Three=3"]),
        // Put in another order.
        (
            &["Four", "Gone", "Three", "One"],
            &["Four=4", "Gone=2", "Three=3", "One=1"],
        ),
        // One taken out, the one behind it renamed too.
        (&["One", "Three", "Vier"], &["One=1", "Three=3", "Vier=4"]),
        // Renamed, and the old name on a new channel (#718).
        (
            &["Song", "Gone", "Three", "Four", "One"],
            &["Song=1", "Gone=2", "Three=3", "Four=4", "One=-"],
        ),
        // Nothing left of the old list but the numbers.
        (&["A", "B", "C", "D"], &["A=1", "B=2", "C=3", "D=4"]),
    ];
    for (new, want) in cases {
        let dir = tempfile::tempdir().unwrap();
        patched(&config_named(dir.path(), &old, &["Out"]));
        assert_eq!(
            sources(&config_named(dir.path(), new, &["Out"])),
            want,
            "{new:?}"
        );
    }
}

/// The lists a review of #726 found: several changes at once.
#[test]
fn a_list_changed_in_several_ways_at_once_mixes_no_subscriptions() {
    let cases: [(&[&str], &[&str], &[&str]); 11] = [
        // Renamed at its number behind channels that changed places.
        (&["A", "B", "C"], &["B", "A", "X"], &["B=2", "A=1", "X=3"]),
        (
            &["A", "B", "C", "D"],
            &["D", "X", "C", "A"],
            &["D=4", "X=2", "C=3", "A=1"],
        ),
        // Put in before a rename: the channel behind the known one is it.
        (
            &["A", "B"],
            &["N", "M", "A", "X"],
            &["N=-", "M=-", "A=1", "X=2"],
        ),
        // Another case is the same name, and the config's spelling wins.
        (&["A", "Gone", "voc"], &["A", "Voc"], &["A=1", "Voc=3"]),
        // An old name on a new channel takes no other channel's sound.
        (
            &["A", "B", "C", "D", "E"],
            &["X", "B", "C", "N", "D", "A"],
            &["X=1", "B=2", "C=3", "N=-", "D=4", "A=-"],
        ),
        (
            &["A", "B", "C", "D"],
            &["C", "X", "Y", "D", "B"],
            &["C=3", "X=2", "Y=-", "D=4", "B=-"],
        ),
        // The name at its old number is the renamed one, not one before it.
        (
            &["A", "B", "C", "D"],
            &["B", "V", "W", "D", "C"],
            &["B=2", "V=-", "W=3", "D=4", "C=-"],
        ),
        // Two renamed at their numbers, the two others in each other's place.
        (
            &["A", "B", "C", "D"],
            &["C", "V", "A", "W"],
            &["C=3", "V=2", "A=1", "W=4"],
        ),
        (
            &["A", "B", "C", "D"],
            &["B", "X", "C", "D", "A"],
            &["B=2", "X=-", "C=3", "D=4", "A=1"],
        ),
        (
            &["A", "B", "C", "D", "E"],
            &["C", "X", "Y", "Z", "E", "B"],
            &["C=3", "X=2", "Y=-", "Z=4", "E=5", "B=-"],
        ),
        (&["A", "B"], &["C"], &["C=1"]),
    ];
    for (old, new, want) in cases {
        let dir = tempfile::tempdir().unwrap();
        patched(&config_named(dir.path(), old, &["Out"]));
        assert_eq!(
            sources(&config_named(dir.path(), new, &["Out"])),
            want,
            "{old:?} to {new:?}"
        );
    }
}

#[test]
fn a_config_that_takes_over_a_controller_s_name_means_that_channel() {
    let cases: [(&[&str], &[&str]); 3] = [
        (&["A", "bass"], &["A=1", "bass=3"]),
        (
            &["A", "New", "B", "Bass"],
            &["A=1", "New=-", "B=2", "Bass=3"],
        ),
        // The channel's own name still stands: the other is a new channel.
        (&["A", "B", "C", "Bass"], &["A=1", "B=2", "C=3", "Bass=-"]),
    ];
    for (new, want) in cases {
        let dir = tempfile::tempdir().unwrap();
        let old = config_named(dir.path(), &["A", "B", "C"], &["Out"]);
        patched(&old);
        saved_state(&old, |s| s.rx[2] = "Bass".into());
        assert_eq!(
            sources(&config_named(dir.path(), new, &["Out"])),
            want,
            "{new:?}"
        );
    }
}

/// Every list of up to `left` more channels from the old ones not in it
/// yet and one new name after another (`N0`, `N1`, ...).
fn all_lists(old: &[&str], list: &mut Vec<String>, left: usize, out: &mut Vec<Vec<String>>) {
    out.push(list.clone());
    if left == 0 {
        return;
    }
    let new = list.iter().filter(|n| n.starts_with('N')).count();
    let next: Vec<String> = (old.iter().map(ToString::to_string))
        .filter(|name| !list.contains(name))
        .chain([format!("N{new}")])
        .collect();
    for name in next {
        list.push(name);
        all_lists(old, list, left - 1, out);
        list.pop();
    }
}

/// All lists of up to 4 old and 5 new channels: no channel gets another's
/// subscription, and one whose name stays keeps its own, unless a new name
/// has its old number (#718).
#[test]
fn no_short_list_gives_a_channel_another_s_subscription() {
    let dir = tempfile::tempdir().unwrap();
    let mut lists = 0;
    for count in 0..=4 {
        let old = &["A", "B", "C", "D"][..count];
        let was = config_named(dir.path(), old, &["Out"]);
        let mut state = DeviceState::from_config(&was);
        for (rx, name) in old.iter().enumerate() {
            assert!(state.set_subscription(&was, rx, Some(sub(name, "peer-device"))));
        }
        let mut all = Vec::new();
        all_lists(old, &mut Vec::new(), 5, &mut all);
        lists += all.len();
        for new in all {
            let names: Vec<&str> = new.iter().map(String::as_str).collect();
            let mut state = state.clone();
            state.follow_channel_names(&config_named(dir.path(), &names, &["Out"]));
            assert_eq!(state.rx, new);
            let of = |rx: usize| state.subscription(rx).map(|s| s.tx_channel.as_str());
            for (rx, name) in names.iter().enumerate() {
                let Some(before) = old.iter().position(|o| o == name) else {
                    // A new name: none, or that of a channel no longer there
                    // (or, #718, whose name went to a new channel).
                    let from = of(rx).and_then(|s| names.iter().position(|n| *n == s));
                    assert!(from.is_none_or(|i| i >= count), "{old:?} to {names:?}");
                    continue;
                };
                let renamed = names.get(before).is_some_and(|n| n.starts_with('N'));
                let own = of(rx) == Some(*name);
                assert!(
                    own || (of(rx).is_none() && rx >= count && renamed),
                    "{old:?} to {names:?}"
                );
            }
            let mut held: Vec<_> = (0..new.len()).filter_map(of).collect();
            held.sort_unstable();
            held.dedup();
            assert_eq!(
                held.len(),
                (0..new.len()).filter_map(of).count(),
                "{old:?} to {names:?}"
            );
        }
    }
    assert!(lists > 1_000, "{lists}");
}

/// A controller's name taken over is no rename of the number it stands at.
#[test]
fn a_name_taken_over_at_another_s_number_leaves_that_one_its_sound() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(dir.path(), &["A", "B", "C", "D"], &["Out"]);
    patched(&old);
    saved_state(&old, |s| s.rx[0] = "H".into());
    let new = config_named(dir.path(), &["C", "H", "V", "D", "B"], &["Out"]);
    assert_eq!(sources(&new), ["C=3", "H=1", "V=-", "D=4", "B=2"]);
}

#[test]
fn a_record_that_is_not_of_the_file_s_lists_is_not_used_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(dir.path(), &["A", "B"], &["Out"]);
    saved_state(&old, |s| s.tx.push("Two".into()));
    let new = config_named(dir.path(), &["A", "B2"], &["Out", "Two"]);
    let log = logged(|| {
        let state = DeviceState::load_or_default(&new).unwrap();
        assert_eq!(state.rx, ["A", "B"]);
    });
    assert!(
        log.contains(" WARN ") && log.contains("recorded names are not of its channels"),
        "{log}"
    );
}

#[test]
fn what_a_controller_set_moves_with_its_channel_and_goes_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(
        dir.path(),
        &["One", "Gone", "Three", "Four"],
        &["Main", "Aux", "Click", "Talk"],
    );
    saved_state(&old, |s| {
        assert!(s.set_subscription(&old, 1, Some(sub("TX 2", "peer-device"))));
        assert!(s.set_subscription(&old, 2, Some(sub("TX 3", "peer-device"))));
        s.rx[3] = "DC Four".into();
        s.tx[2] = "DC Click".into();
        s.set_multicast(0, &[1, 2, 4]);
        s.set_multicast(1, &[2]);
    });
    let new = config_named(
        dir.path(),
        &["One", "Three", "Four"],
        &["Main", "Click", "Talk"],
    );
    let log = logged(|| {
        let state = DeviceState::load_or_default(&new).unwrap();
        assert_eq!(state.rx, ["One", "Three", "DC Four"]);
        assert_eq!(state.tx, ["Main", "DC Click", "Talk"]);
        assert_eq!(state.subscription(1), Some(&sub("TX 3", "peer-device")));
        assert_eq!(state.subscription(2), None);
        let kept = |slot, channels: &[u16]| SavedMulticast {
            slot,
            channels: channels.to_vec(),
        };
        assert_eq!(state.multicast, [kept(0, &[1, 3])]);
    });
    // By number, never by name.
    assert!(
        log.contains("rx=[(3, 2), (4, 3)] tx=[(3, 2), (4, 3)]"),
        "{log}"
    );
    assert!(
        log.contains(" WARN ") && log.contains("rx=[2] tx=[2]"),
        "{log}"
    );
    for name in ["One", "Gone", "Three", "Four", "Aux", "Click", "Talk"] {
        assert!(!log.contains(name), "{log} holds a name");
    }
}

#[test]
fn a_channel_taken_out_with_nothing_set_for_it_is_no_warning() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(dir.path(), &["One", "Gone", "Three"], &["Out", "Click"]);
    saved_state(&old, |s| {
        assert!(s.set_subscription(&old, 2, Some(sub("TX 3", "peer-device"))));
    });
    let new = config_named(dir.path(), &["One", "Three"], &["Out"]);
    let log = logged(|| {
        DeviceState::load_or_default(&new).unwrap();
    });
    assert!(!log.contains(" WARN "), "{log}");
}

#[test]
fn a_file_without_the_record_warns_when_channels_stand_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_named(dir.path(), &["One", "Gone", "Three", "Four"], &["Out"]);
    saved_state(&old, |s| {
        assert!(s.set_subscription(&old, 0, Some(sub("TX 1", "peer-device"))));
    });
    without_the_record(&old);
    // The same list, one put at the end: nothing moved.
    let more = config_named(
        dir.path(),
        &["One", "Gone", "Three", "Four", "Five"],
        &["Out"],
    );
    let log = logged(|| {
        DeviceState::load_or_default(&more).unwrap();
    });
    assert!(!log.contains(" WARN "), "{log}");
    without_the_record(&more);
    let new = config_named(
        dir.path(),
        &["One", "New", "Gone", "Three", "Four", "FIVE"],
        &["Out"],
    );
    let log = logged(|| {
        DeviceState::load_or_default(&new).unwrap();
    });
    assert!(
        log.contains(" WARN ") && log.contains("rx=[3, 4, 5, 6] tx=[]"),
        "{log}"
    );
    assert!(!log.contains("Three"), "{log}");
}
