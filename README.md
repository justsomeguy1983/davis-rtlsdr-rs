# davis-rtlsdr

Live weather from your wireless Davis Vantage Pro2 or Vantage Vue, received directly with a
cheap RTL-SDR USB dongle. No Davis console, no WeatherLink subscription, no cloud.

```
 Davis weather station 1  |  08:57:23  |  Receiving
 Channel 24 (914.461 MHz)  |  Last packet: 0 s ago

 ┌────────────────────┬─────────────┬─────────┬─────────┬──────────┬────────┐
 │  Reading           │         Now │     Low │    High │  Updated │    Age │
 ├────────────────────┼─────────────┼─────────┼─────────┼──────────┼────────┤
 │  Temperature       │     39.6 °F │    39.2 │    39.6 │ 08:57:15 │    8 s │
 │  Humidity          │      67.4 % │    66.8 │    67.4 │ 08:56:34 │   49 s │
 │* Wind speed        │       2 mph │         │       5 │ 08:57:23 │    0 s │
 │* Wind direction    │    340° NNW │         │         │ 08:57:23 │    0 s │
 │  Wind gust         │       5 mph │         │       5 │ 08:57:10 │   13 s │
 │* Rain rate         │  0.00 in/hr │         │    0.00 │ 08:57:23 │    0 s │
 │  Rain today        │     0.00 in │         │         │ 08:57:18 │    5 s │
 │  Rain since start  │     0.00 in │         │         │ 08:57:18 │    5 s │
 │  Solar cell        │      2.87 V │         │         │ 08:53:50 │  3 min │
 │  Supercapacitor    │      2.84 V │         │         │ 08:55:33 │  1 min │
 │* Station battery   │          OK │         │         │ 08:57:23 │    0 s │
 └────────────────────┴─────────────┴─────────┴─────────┴──────────┴────────┘
 * = just updated  |  Packets: 107 received, 0 missed since 08:52:10
```

- **Nearly every packet.** The station hops between 51 channels, and this follows
  it, so you get a wind reading about every 2.5 seconds.
- **No setup.** It finds your station and its ID by itself.
- **Works with dashboards.** The latest readings are available as JSON over HTTP,
  with [ready-made settings for Homepage](#homepage).
- **Rain today** is remembered when you restart it.

## What you need

- **A wireless Davis Vantage Pro2 or a Vantage Vue for the US market** (902-928 MHz).
  Stations for Europe and other regions use other frequencies and will not work.
- **An RTL-SDR dongle** with an antenna that is reasonable for 915 MHz.
- **A 64-bit Linux computer.**

Tested with a wireless Vantage Pro2, an RTL-SDR Blog V4 (R828D tuner) and an older
R820T dongle, on Debian 13. The Vantage Vue uses the same protocol, but nobody has
reported trying it yet. Neither has a Raspberry Pi. If you do, please open an issue
and say how it went.

The outdoor station does not measure barometric pressure or indoor conditions, so
those are not available. UV and solar radiation show up if your station has the
sensors.

## Install

On Debian, Ubuntu or Raspberry Pi OS:

```bash
sudo apt install cargo librtlsdr-dev
cargo install --git https://github.com/justsomeguy1983/davis-rtlsdr-rs
```

This needs Rust 1.77 or newer. If your distribution has an older one, install Rust
from [rustup.rs](https://rustup.rs) instead of the `cargo` package.

The program is now at `~/.cargo/bin/davis-rtlsdr`. If your shell cannot find it as
`davis-rtlsdr`, use the full path, or add `~/.cargo/bin` to your `PATH`.

## Use

```bash
davis-rtlsdr --table
```

The first packet can take over two minutes, because the program waits for the station
to come by the channel it listens on. After that, the table fills in within a minute
or two. Press Ctrl+C to stop.

| Command | What it does |
|---|---|
| `davis-rtlsdr --table` | Table that updates in place |
| `davis-rtlsdr --scan` | Lists the stations in range and their IDs |
| `davis-rtlsdr --id 3 --table` | Follows only the station with ID 3 |
| `davis-rtlsdr --vue --table` | For a Vantage Vue, which reports wind direction differently |
| `davis-rtlsdr --http 8080` | Serves the latest readings at `http://HOST:8080/current` |
| `davis-rtlsdr -q --json` | Prints one JSON object per packet |
| `davis-rtlsdr --help` | Shows all options |

**If a neighbor has a Davis station too,** use `--scan` to see which IDs are around,
then `--id` to pick yours. Without `--id`, it follows the first station it hears.

## JSON over HTTP

`GET /current` returns the latest value of everything:

```json
{"temp_f": 36.6, "humidity": 77.2, "wind_mph": 0, "wind_dir_deg": 164.5,
 "gust_mph": 2, "rain_rate_in_hr": 0.0, "rain_count": 69, "rain_today_in": 0.0,
 "battery_ok": true, "last_packet": "2026-12-26T00:48:08Z", "receiving": true, "station_id": 1}
```

- A reading that has not arrived yet is `null`.
- `rain_count` is the station's own counter of bucket tips (0.01 in each). It goes back
  to 0 after 127 and keeps counting while this program is not running.
- When the signal is lost, the last readings stay. Check `receiving` or
  `last_packet` (in UTC) to see whether they are current.
- There is no password or encryption. Use it on a network you trust, and do not make
  it reachable from the internet. `--http 127.0.0.1:8080` limits it to the same
  computer.

### Homepage

[Homepage](https://gethomepage.dev) can show the readings with its Custom API widget.
In `services.yaml`, with `HOST` replaced by the address of the computer with the
dongle:

```yaml
- Weather:
    - Weather station:
        widget:
          type: customapi
          url: http://HOST:8080/current
          refreshInterval: 5000
          mappings:
            - field: temp_f
              label: Temperature
              suffix: "°F"
            - field: humidity
              label: Humidity
              suffix: "%"
            - field: wind_mph
              label: Wind
              suffix: "mph"
            - field: rain_today_in
              label: Rain today
              suffix: "in"
```

## Run it all the time

This starts it at boot with `--http 8080`, and starts it again if it stops, for
example because the dongle was unplugged:

```bash
mkdir -p ~/.config/systemd/user
curl -o ~/.config/systemd/user/davis-rtlsdr.service https://raw.githubusercontent.com/justsomeguy1983/davis-rtlsdr-rs/main/contrib/davis-rtlsdr.service
systemctl --user daemon-reload
systemctl --user enable --now davis-rtlsdr
sudo loginctl enable-linger $USER
```

See what it is doing with `journalctl --user -u davis-rtlsdr`. Only one program can
use the dongle, so stop it with `systemctl --user stop davis-rtlsdr` before using
`--table` or `--scan`.

## Troubleshooting

**"no RTL-SDR device" or "open failed"**
- Another program may be using the dongle, including another copy of this one.
- Your user may not have access to it. On Debian, run
  `sudo usermod -aG plugdev $USER`, log out and in again, and replug the dongle.
- If the message mentions `usb_claim_interface`, the system may be using the dongle as
  a TV tuner. Unload that driver with `sudo modprobe -r dvb_usb_rtl28xxu`.

**No station found after three minutes**
- Check the antenna, and move it closer to the station or to a window.
- Try a fixed gain, such as `--gain 40`. If the station is very close, try a lower
  one, such as `--gain 20`.
- Leave out `--id`, or use `--scan` to see what is in range.
- Make sure that your station is the US version.

**Something else?** Run it without `--table` or `-q` to see what it receives, and put
that output in an [issue](https://github.com/justsomeguy1983/davis-rtlsdr-rs/issues).

## Good to know

- Highs, lows and "rain since start" begin when you start the program. "Rain today"
  begins at midnight, local time.
- Rain that falls while the program is off is added when it starts again on the same
  day, up to 1.27 inches. If it was off across midnight, that rain is left out.
- Today's rain is kept in `~/.local/state/davis-rtlsdr/stations`.
- Rain assumes the US bucket, 0.01 inch per tip.

## Development

```bash
git clone https://github.com/justsomeguy1983/davis-rtlsdr-rs
cd davis-rtlsdr-rs
cargo test
```

The tests need no radio. `--replay FILE` decodes a recording of one channel, made
with `rtl_sdr -s 268800`.

| File | Contents |
|---|---|
| `src/demod.rs` | From radio samples to packets |
| `src/protocol.rs` | Channels, hop sequence, checksum, decoding of readings |
| `src/tracker.rs` | Following the station, and finding it again when lost |
| `src/rtlsdr.rs` | Access to the dongle through librtlsdr |
| `src/table.rs`, `src/http.rs`, `src/scan.rs` | `--table`, `--http` and `--scan` |
| `src/state.rs` | What is remembered between runs |

## Credits

The protocol was worked out by others. This program builds on
[rtldavis](https://github.com/bemasher/rtldavis) by Douglas Hall and
[its continuation](https://github.com/lheijst/rtldavis) and
[weewx-rtldavis](https://github.com/lheijst/weewx-rtldavis) by Luc Heijst. If you use
[WeeWX](https://weewx.com), weewx-rtldavis is the one to look at.

Written with the help of Claude Code.

Not affiliated with Davis Instruments. License: [GPLv3](LICENSE).
