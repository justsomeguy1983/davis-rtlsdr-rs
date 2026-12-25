# davis-rtlsdr (Rust)

Receives and decodes Davis Vantage Pro2 / Vue ISS packets (US 902-928 MHz) with
an RTL-SDR dongle, following the station's 51-channel hop sequence. Rust port of
`../davis-rtlsdr/davis_rtlsdr.py`, with the same options and output.

Build (needs `cargo` and `librtlsdr-dev`):

    cargo build --release

Run:

    target/release/davis-rtlsdr              # transmitter ID 1, with status lines
    target/release/davis-rtlsdr --table      # weather table that updates in place
    target/release/davis-rtlsdr -q --json    # one JSON object per packet, nothing else
    target/release/davis-rtlsdr --help

Test without a radio:

    cargo test
    target/release/davis-rtlsdr --selftest
    target/release/davis-rtlsdr --replay capture.cu8   # one channel, 268800 S/s

Protocol details come from rtldavis (Douglas Hall / Luc Heijst, GPLv3) and
weewx-rtldavis.
