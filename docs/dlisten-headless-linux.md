# dlisten on a headless Linux box (systemd)

dlisten plays a Dante flow on a local output. On a desktop it starts at the user's logon (`--autostart on`, an XDG autostart entry). A headless box has no desktop session, so it runs dlisten as a systemd service instead (#539: a camera box feeding a PA mixer from an ALSA USB card).

## What the box needs

- **A Dante leg:** an interface with an address on the Dante VLAN. dlisten is a Dante device of its own. A LAN-only address is not enough. Name the leg with `--iface <name>`.
- **The released binary:** `dlisten-v<version>-linux-x86_64` from the dstack release, checked against its `.sha256`.
- **A writable directory for the state and the log**, because a read-only root cannot hold them. `StateDirectory=` below gives `/var/lib/dlisten`. If `/var` is read-only on the box too, point `--state` at the box's writable mount.
- **Read access to the sound card:** the service user in the `audio` group.

## Find the output

```
dlisten --list-outputs
```

On Linux cpal lists every ALSA PCM of a card (`hw:`, `plughw:`, `hdmi:`, `dmix:` ...) under the card's description, so one name appears several times. Each line ends with the output's id, which tells them apart:

```
  HDA Intel PCH, HDMI 1 (48000 Hz, 2 ch, i32) id=alsa:hw:CARD=PCH,DEV=7
  HDA Intel PCH, HDMI 1 (48000 Hz, 2 ch, f32) id=alsa:plughw:CARD=PCH,DEV=7
  USB Audio and HID, USB Audio (48000 Hz, 2 ch, i16) id=alsa:plughw:CARD=HID,DEV=0
```

`--output` takes, in this order (any case): an id (with or without `alsa:`), an exact name, a part of a name, a part of an id. Pin a Linux output by its id, never by a name that repeats: `--output plughw:CARD=PCH,DEV=7`, or `--output plughw:CARD=HID` for the first PCM of the card `HID`. Use the card's stable name (`CARD=<id>`), never a card number, because card numbers move between boots (both forms are listed). Prefer `plughw:`: it converts the format to what the card takes. An output another program holds lists as `no default config: ... busy`.

While the named output is missing, dlisten plays nothing and waits for it. It never falls back to another output.

On Linux dlisten asks the output for a period of its app buffer's chunk (10 ms by default: 480 frames at 48 kHz, two periods of buffer), within what the device takes; the `playing on the output` line logs it (`period=`). A device that refuses it opens with its own period and a WARN. ALSA's own default on an HDMI PCM is far longer (16384 frames, 0.34 s), which the 11 ms FIFO cannot ride: dstack #539.

## The unit

`/etc/systemd/system/dlisten.service`. Replace each `<...>` with your value.

```ini
[Unit]
Description=dlisten: Dante audio to the local output
Wants=network-online.target
After=network-online.target sound.target

[Service]
User=<user>
SupplementaryGroups=audio
StateDirectory=dlisten
ExecStart=/usr/local/bin/dlisten \
    --name <device-name> \
    --iface <dante-leg> \
    --output <id from --list-outputs> \
    --rate 48000 \
    --state /var/lib/dlisten/<device-name>.toml \
    --subscribe 1=<tx channel>@<transmitter> \
    --subscribe 2=<tx channel>@<transmitter>
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
```

```
systemctl daemon-reload && systemctl enable --now dlisten
```

- `Restart=always` brings dlisten back after a failed start, for example when the Dante leg has no address yet at boot (a late DHCP lease), or after an exit.
- What Dante Controller does to a channel later wins over `--subscribe` and is kept in the state file: another source, and since v1.7.4 a source taken off (the channel stays empty until a controller gives it one).
- dlisten asks for no real-time priority and no CPU pinning, and the unit sets none.

## Check it

- `journalctl -u dlisten` and `/var/lib/dlisten/<device-name>.toml.log` hold the status every 10 s.
- After a service, check four things:
  - the device is running;
  - the flow is granted (`RX flow granted device=<transmitter>`);
  - `rx_loss` is 0;
  - the output has no underruns.
- `/proc/asound/card<N>/pcm<D>p/sub0/hw_params` shows the period and buffer the output runs with.
- A card that refused the chunk-sized period plays with its own; a long one needs a larger `--app-buffer-ms`: at least half the period plus one block (see `dlisten --help`).
