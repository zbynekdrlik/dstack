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

cpal lists ALSA names such as `plughw:CARD=HID,DEV=0`. `--output` takes the exact name, or else the first output whose name holds the text, in any case. Use the card's stable name, `plughw:CARD=<id>`, never a card number, because card numbers move between boots. Prefer `plughw:`: it converts the rate and format to what the card takes (for example a 48 kHz S16_LE USB card).

While the named output is missing, dlisten plays nothing and waits for it. It never falls back to another output.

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
    --output plughw:CARD=<id> \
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
- A subscription set later in Dante Controller wins over `--subscribe`, and it is kept in the state file.
- dlisten asks for no real-time priority and no CPU pinning, and the unit sets none.

## Check it

- `journalctl -u dlisten` and `/var/lib/dlisten/<device-name>.toml.log` hold the status every 10 s.
- After a service, check four things:
  - the device is running;
  - the flow is granted (`RX flow granted device=<transmitter>`);
  - `rx_loss` is 0;
  - the output has no underruns.
- An ALSA card with a long period needs a larger `--app-buffer-ms`: at least half the period plus one block (see `dlisten --help`).
