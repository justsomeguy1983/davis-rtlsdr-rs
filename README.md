# davis-rtlsdr (Rust)

Receives and decodes Davis Vantage Pro2 / Vue ISS packets (US 902-928 MHz) with
an RTL-SDR dongle, following the station's 51-channel hop sequence.

Build (needs `cargo` and `librtlsdr-dev`):

    cargo build --release

Run:

    target/release/davis-rtlsdr              # follow the first station heard, with status lines
    target/release/davis-rtlsdr --scan       # which stations are in range, and their IDs
    target/release/davis-rtlsdr --table      # weather table that updates in place
    target/release/davis-rtlsdr --http 8080  # also serve http://HOST:8080/current
    target/release/davis-rtlsdr -q --json    # one JSON object per packet, nothing else
    target/release/davis-rtlsdr --id 3       # follow only the station with this ID
    target/release/davis-rtlsdr --help

Today's rain and which stations are a Vantage Vue are kept in
`~/.local/state/davis-rtlsdr/stations`.

## Homepage

With `--http 8080`, [Homepage](https://gethomepage.dev) can show the readings with
its Custom API widget. In `services.yaml`:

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

Other fields: `wind_dir_deg`, `gust_mph`, `rain_rate_in_hr`, `battery_ok`,
`last_packet` (UTC; use `format: relativeDate`), `receiving`, `station_id`, `is_vue`.
Readings not received yet are `null`. There is no password: use it on a network
you trust.

## Testing

Without a radio:

    cargo test
    target/release/davis-rtlsdr --selftest
    target/release/davis-rtlsdr --replay capture.cu8   # one channel, 268800 S/s

Protocol details come from rtldavis (Douglas Hall / Luc Heijst, GPLv3) and
weewx-rtldavis.
