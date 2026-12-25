//! `--table`: a weather table that updates in place on the terminal.

use crate::protocol::{Message, Value};
use std::io::Write;

/// How long a new value keeps its asterisk, in seconds.
const MARK_SECS: f64 = 1.5;
const REDRAW_SECS: f64 = 0.25;

#[derive(Clone, Copy, PartialEq)]
enum Extremes {
    None,
    High,
    Both,
}

struct RowSpec {
    key: &'static str,
    label: &'static str,
    unit: &'static str,
    decimals: usize,
    extremes: Extremes,
    /// Shown before the first value arrives. Other rows appear once received,
    /// because not every station has those sensors.
    always: bool,
}

const fn row(
    key: &'static str,
    label: &'static str,
    unit: &'static str,
    decimals: usize,
    extremes: Extremes,
    always: bool,
) -> RowSpec {
    RowSpec { key, label, unit, decimals, extremes, always }
}

const DIRECTION: &str = "wind_dir_deg";
const RAIN_TOTAL: &str = "rain_total";
const BATTERY: &str = "battery";

const ROWS: [RowSpec; 13] = [
    row("temp_f", "Temperature", " °F", 1, Extremes::Both, true),
    row("humidity_pct", "Humidity", " %", 1, Extremes::Both, true),
    row("wind_speed_mph", "Wind speed", " mph", 0, Extremes::High, true),
    row(DIRECTION, "Wind direction", "°", 0, Extremes::None, true),
    row("wind_gust_mph", "Wind gust", " mph", 0, Extremes::High, true),
    row("rain_rate_in_hr", "Rain rate", " in/hr", 2, Extremes::High, true),
    row("rain_today_in", "Rain today", " in", 2, Extremes::None, true),
    row(RAIN_TOTAL, "Rain since start", " in", 2, Extremes::None, true),
    row("uv_index", "UV index", "", 1, Extremes::High, false),
    row("solar_w_m2", "Solar radiation", " W/m²", 0, Extremes::High, false),
    row("solar_cell_v", "Solar cell", " V", 2, Extremes::None, false),
    row("supercap_v", "Supercapacitor", " V", 2, Extremes::None, false),
    row(BATTERY, "Station battery", "", 0, Extremes::None, true),
];

struct Reading {
    now: f64,
    low: f64,
    high: f64,
    /// Time of the update on the receiver's clock, and as local time of day.
    at: f64,
    clock: String,
}

/// What the receiver is doing, for the header.
pub struct Status {
    pub tracking: bool,
    /// Expected packets missed in a row.
    pub misses: u32,
    pub channel: usize,
    pub mhz: f64,
}

pub struct Table {
    /// None until a station was heard.
    id: Option<u8>,
    started: String,
    readings: [Option<Reading>; ROWS.len()],
    rain_total: f64,
    last_packet: Option<f64>,
    received: u64,
    missed: u64,
}

impl Table {
    fn new(id: Option<u8>, started: String) -> Self {
        Table {
            id,
            started,
            readings: std::array::from_fn(|_| None),
            rain_total: 0.0,
            last_packet: None,
            received: 0,
            missed: 0,
        }
    }

    fn update(&mut self, msg: &Message, at: f64, clock: &str) {
        self.received += 1;
        self.last_packet = Some(at);
        for (key, value) in &msg.fields {
            let v = value.as_f64();
            match *key {
                "rain_in" => self.rain_total += v,
                key => self.set(key, v, at, clock),
            }
        }
        if msg.rain_count().is_some() {
            self.set(RAIN_TOTAL, self.rain_total, at, clock);
        }
        self.set(BATTERY, f64::from(u8::from(msg.battery_low)), at, clock);
    }

    fn set(&mut self, key: &str, now: f64, at: f64, clock: &str) {
        let Some(i) = ROWS.iter().position(|r| r.key == key) else { return };
        let (low, high) = match &self.readings[i] {
            Some(old) => (old.low.min(now), old.high.max(now)),
            None => (now, now),
        };
        self.readings[i] = Some(Reading { now, low, high, at, clock: clock.to_string() });
    }

    fn render(&self, status: &Status, now: f64, clock: &str) -> Vec<String> {
        let state = match (status.tracking, self.last_packet) {
            (true, _) if status.misses >= 3 => {
                format!("No signal, {} packets missed in a row", status.misses)
            }
            (true, _) => "Receiving".into(),
            (false, None) => "Searching (can take over 2 minutes)".into(),
            (false, Some(_)) => "Signal lost, searching".into(),
        };
        let last = self.last_packet.map_or("none yet".into(), |t| format!("{} ago", age(now - t)));
        let rule = |l: &str, m: &str, r: &str| {
            let widths = [20, 13, 9, 9, 10, 8];
            format!(" {l}{}{r}", widths.map(|w| "─".repeat(w)).join(m))
        };
        let mut out = vec![
            match self.id {
                Some(id) => format!(" Davis weather station {id}  |  {clock}  |  {state}"),
                None => format!(" Davis weather station  |  {clock}  |  {state}"),
            },
            format!(
                " Channel {} ({:.3} MHz)  |  Last packet: {last}",
                status.channel, status.mhz
            ),
            String::new(),
            rule("┌", "┬", "┐"),
            line(["  Reading", "Now", "Low", "High", "Updated", "Age"]),
            rule("├", "┼", "┤"),
        ];
        for (spec, reading) in ROWS.iter().zip(&self.readings) {
            let Some(r) = reading else {
                if spec.always {
                    out.push(line([&format!("  {}", spec.label), "--", "", "", "", ""]));
                }
                continue;
            };
            let mark = if now - r.at < MARK_SECS { '*' } else { ' ' };
            let number = |v: f64| format!("{v:.*}", spec.decimals);
            let current = with_unit(spec, r.now);
            let low = if spec.extremes == Extremes::Both { number(r.low) } else { String::new() };
            let high = if spec.extremes == Extremes::None { String::new() } else { number(r.high) };
            let label = format!("{mark} {}", spec.label);
            out.push(line([&label, &current, &low, &high, &r.clock, &age(now - r.at)]));
        }
        out.push(rule("└", "┴", "┘"));
        out.push(format!(
            " * = just updated  |  Packets: {} received, {} missed since {}",
            self.received, self.missed, self.started
        ));
        out
    }
}

fn with_unit(spec: &RowSpec, v: f64) -> String {
    match spec.key {
        BATTERY => if v == 0.0 { "OK" } else { "LOW" }.to_string(),
        DIRECTION => format!("{v:.0}° {}", compass(v)),
        _ => format!("{v:.*}{}", spec.decimals, spec.unit),
    }
}

/// A reading as text, such as "Temperature 38.5 °F"; None if it has no name.
pub fn describe(key: &str, value: &Value) -> Option<String> {
    let spec = ROWS.iter().find(|r| r.key == key)?;
    Some(format!("{} {}", spec.label, with_unit(spec, value.as_f64())))
}

fn line(c: [&str; 6]) -> String {
    format!(
        " │{:<20}│{:>12} │{:>8} │{:>8} │{:>9} │{:>7} │",
        c[0], c[1], c[2], c[3], c[4], c[5]
    )
}

fn age(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s / 60),
        _ => format!("{} h", s / 3600),
    }
}

fn compass(deg: f64) -> &'static str {
    const NAMES: [&str; 16] = [
        "N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW",
        "NW", "NNW",
    ];
    NAMES[(deg / 22.5).round() as usize % NAMES.len()]
}

/// The table on a terminal's alternate screen. Dropping it restores the normal
/// screen and leaves the last table there.
pub struct Screen {
    table: Table,
    frame: Vec<String>,
    drawn_at: f64,
}

impl Screen {
    pub fn open(started: String) -> Result<Self, String> {
        // alternate screen, hidden cursor, no line wrapping, clear
        print("\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[2J")?;
        Ok(Screen {
            table: Table::new(None, started),
            frame: Vec::new(),
            drawn_at: f64::NEG_INFINITY,
        })
    }

    pub fn packet(&mut self, msg: &Message, at: f64, clock: &str) {
        self.table.update(msg, at, clock);
        self.drawn_at = f64::NEG_INFINITY; // show it at once
    }

    /// Show this station, starting over if it is not the one shown so far.
    pub fn follow(&mut self, id: u8) {
        if self.table.id != Some(id) {
            self.table = Table::new(Some(id), std::mem::take(&mut self.table.started));
        }
    }

    pub fn missed(&mut self) {
        self.table.missed += 1;
    }

    /// Redraw if something changed or the ages are due for an update.
    pub fn refresh(&mut self, status: &Status, now: f64, clock: &str) -> Result<(), String> {
        if now - self.drawn_at < REDRAW_SECS {
            return Ok(());
        }
        self.drawn_at = now;
        self.frame = self.table.render(status, now, clock);
        let mut text = String::from("\x1b[H");
        for l in &self.frame {
            text += l;
            text += "\x1b[K\r\n";
        }
        print(&(text + "\x1b[J"))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // nothing useful can be done if the terminal is gone
        let _ = print("\x1b[?7h\x1b[?25h\x1b[?1049l");
        let _ = print(&self.frame.iter().map(|l| format!("{l}\n")).collect::<String>());
    }
}

fn print(text: &str) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| format!("cannot write output: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::decode;

    const STATUS: Status = Status { tracking: true, misses: 0, channel: 24, mhz: 914.4614 };
    const TEMP: [u8; 8] = [0x80, 0x04, 0xF9, 0x18, 0x1B, 0x00, 0x04, 0x57]; // 38.5 F
    const WARMER: [u8; 8] = [0x80, 0x04, 0xF9, 0x1B, 0xD9, 0x00, 0, 0]; // 44.5 F

    fn row_of(frame: &[String], label: &str) -> String {
        frame.iter().find(|l| l.contains(label)).cloned().unwrap_or_default()
    }

    #[test]
    fn table_lines_have_equal_width() {
        let mut t = Table::new(Some(1), "10:00:00".into());
        t.update(&decode(&TEMP, false), 0.0, "10:00:01");
        let frame = t.render(&STATUS, 5000.0, "11:23:21");
        let widths: Vec<usize> = frame
            .iter()
            .filter(|l| l.starts_with([' ']) && l.contains(['│', '─']))
            .map(|l| l.chars().count())
            .collect();
        assert!(widths.len() > 10 && widths.iter().all(|&w| w == widths[0]), "{widths:?}");
    }

    #[test]
    fn marks_only_fresh_values_and_keeps_extremes() {
        let mut t = Table::new(Some(1), "10:00:00".into());
        t.update(&decode(&WARMER, false), 0.0, "10:00:00");
        t.update(&decode(&TEMP, false), 10.0, "10:00:10");
        let fresh = row_of(&t.render(&STATUS, 10.5, ""), "Temperature");
        assert!(fresh.contains("* Temperature") && fresh.contains("38.5 °F"), "{fresh}");
        assert!(fresh.contains("44.5"), "high is kept: {fresh}");
        let frame = t.render(&STATUS, 15.0, "");
        let later = row_of(&frame, "Temperature");
        assert!(!later.contains('*') && later.contains("5 s"), "{later}");
        assert!(row_of(&frame, "Humidity").contains("--"));
        assert!(row_of(&frame, "UV index").is_empty());
    }

    #[test]
    fn rain_adds_up() {
        let mut t = Table::new(Some(1), String::new());
        for tips in [0.0, 0.02, 0.01] {
            let mut m = decode(&[0xE0, 0, 0, 0x45, 0x01, 0, 0, 0], false);
            m.fields.push(("rain_in", Value::Float(tips)));
            t.update(&m, 0.0, "");
        }
        assert!(row_of(&t.render(&STATUS, 0.0, ""), "Rain since").contains("0.03 in"));
    }

    #[test]
    fn compass_points() {
        assert_eq!([0.0, 11.0, 12.0, 348.3, 349.0, 270.0].map(compass), ["N", "N", "NNE", "NNW", "N", "W"]);
    }
}
