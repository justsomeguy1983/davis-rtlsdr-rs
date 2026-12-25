//! Davis ISS protocol: channel table, hop sequence, CRC and payload decoding.
//! Details from rtldavis (Douglas Hall / Luc Heijst, GPLv3) and weewx-rtldavis.

/// Tuning frequencies for the dongle. The signal sits ~FS/4 below these and is
/// shifted to baseband in software (keeps it away from the RTL DC spike).
#[rustfmt::skip]
pub const US_CHANNELS: [u32; 51] = [
    902419338, 902921088, 903422839, 903924589, 904426340, 904928090,
    905429841, 905931591, 906433342, 906935092, 907436843, 907938593,
    908440344, 908942094, 909443845, 909945595, 910447346, 910949096,
    911450847, 911952597, 912454348, 912956099, 913457849, 913959599,
    914461350, 914963100, 915464850, 915966601, 916468351, 916970102,
    917471852, 917973603, 918475353, 918977104, 919478854, 919980605,
    920482355, 920984106, 921485856, 921987607, 922489357, 922991108,
    923492858, 923994609, 924496359, 924998110, 925499860, 926001611,
    926503361, 927005112, 927506862,
];

#[rustfmt::skip]
pub const HOP_PATTERN: [usize; 51] = [
    0, 19, 41, 25, 8, 47, 32, 13, 36, 22, 3, 29, 44, 16, 5, 27, 38,
    10, 49, 21, 2, 30, 42, 14, 48, 7, 24, 34, 45, 1, 17, 39, 26, 9,
    31, 50, 37, 12, 20, 33, 4, 43, 28, 15, 35, 6, 40, 11, 23, 46, 18,
];

pub const N_HOPS: usize = HOP_PATTERN.len();

/// CRC-16/CCITT, poly 0x1021, init 0. Over a whole valid payload it is 0.
pub fn crc16_ccitt(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |mut crc, &b| {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
        crc
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
}

impl Value {
    pub fn as_f64(&self) -> f64 {
        match self {
            Value::Int(n) => *n as f64,
            Value::Float(x) => *x,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Int(v) => write!(f, "{v}"),
            Value::Float(v) => write!(f, "{v:?}"), // keeps the ".0"
        }
    }
}

#[derive(Clone, Debug)]
pub struct Message {
    /// Transmitter ID as shown on the console / DIP switches (1-8).
    pub id: u8,
    pub kind: u8,
    pub battery_low: bool,
    pub raw: [u8; 8],
    pub fields: Vec<(&'static str, Value)>,
}

impl Message {
    /// Whether this carries a reading that only the Vantage Vue sends: supercap
    /// or solar cell voltage (according to weewx-rtldavis).
    pub fn is_vue_only(&self) -> bool {
        self.fields.iter().any(|(k, _)| matches!(*k, "supercap_v" | "solar_cell_v"))
    }

    pub fn rain_count(&self) -> Option<i64> {
        self.fields.iter().find_map(|(k, v)| match v {
            Value::Int(n) if *k == "rain_count" => Some(*n),
            _ => None,
        })
    }
}

/// Round to a number of decimals through the exact decimal value, as Python does.
pub fn round_to(x: f64, decimals: usize) -> f64 {
    format!("{x:.decimals$}").parse().unwrap_or(x)
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02X}")).collect()
}

/// Decode an 8-byte payload whose CRC was already verified.
pub fn decode(d: &[u8; 8], vue: bool) -> Message {
    let mut fields = Vec::new();
    let mut float = |k: &'static str, v: f64, decimals: usize| {
        fields.push((k, Value::Float(round_to(v, decimals))));
    };

    let (speed, dir) = (d[1], d[2]);
    let wind = speed != 0 || dir != 0;
    if wind {
        let w = f64::from(dir);
        let deg = match dir {
            _ if vue => w * 1.40625 + 0.3,
            0 => 5.0,
            255 => 355.0,
            _ => 9.0 + (w - 1.0) * 342.0 / 253.0,
        };
        float("wind_dir_deg", deg, 1);
    }

    let kind = d[0] >> 4;
    let (b3, b4, b5) = (i32::from(d[3]), i32::from(d[4]), i32::from(d[5]));
    let v10 = (b3 << 2) | (b4 >> 6);
    let v = f64::from(v10);
    let digital = b4 & 0x08 != 0;
    let mut int = None;
    match kind {
        0x2 if v10 != 0x3FF => float("supercap_v", v / 300.0, 2),
        0x4 if v10 != 0x3FF => float("uv_index", v / 50.0, 1),
        0x5 => {
            let ticks = ((b4 & 0x30) << 4) | b3; // time between bucket tips
            let rate = if ticks == 0x3FF {
                0.0
            } else {
                // light rain counts seconds, heavy rain 1/16 s
                let secs = f64::from(ticks) / if b4 & 0x40 != 0 { 1.0 } else { 16.0 };
                if secs > 0.0 { 36.0 / secs } else { 0.0 }
            };
            float("rain_rate_in_hr", rate, 2);
        }
        0x6 if v10 < 0x3FE => int = Some(("solar_w_m2", (v * 1.757936).round_ties_even() as i64)),
        0x7 if v10 != 0x3FF => float("solar_cell_v", v / 300.0, 2),
        0x8 => {
            let raw = (b3 << 4) | (b4 >> 4);
            if raw != 0xFFC {
                if digital {
                    let signed = if raw & 0x800 != 0 { raw - 0x1000 } else { raw };
                    float("temp_f", f64::from(signed) / 10.0, 1);
                } else {
                    int = Some(("temp_analog_raw", i64::from(raw >> 2)));
                }
            }
        }
        0x9 if b3 != 0 || b5 >> 4 != 0 => int = Some(("wind_gust_mph", i64::from(b3))),
        0xA => {
            let raw = ((b4 >> 4) << 8) | b3;
            if raw != 0 {
                let r = f64::from(raw);
                float("humidity_pct", if digital { r / 10.0 } else { r * -0.301 + 710.23 }, 1);
            }
        }
        // rolls over at 128; 0.01 in per tip
        0xE if b3 != 0x80 => int = Some(("rain_count", i64::from(b3 & 0x7F))),
        _ => {}
    }
    if wind {
        fields.insert(0, ("wind_speed_mph", Value::Int(i64::from(speed))));
    }
    if let Some((k, n)) = int {
        fields.push((k, Value::Int(n)));
    }

    Message { id: (d[0] & 7) + 1, kind, battery_low: d[0] & 0x08 != 0, raw: *d, fields }
}

/// Which channel a packet was really sent on, given the channel the dongle was
/// tuned to and the carrier offset it was received at. Also returns the offset
/// that remains on the real channel, which is the dongle's own frequency error.
///
/// A strong station leaks through the dongle's filters from nearby channels.
/// Sampling folds it to (spacing * distance) modulo the sample rate, where it
/// decodes perfectly well: channel 2 shows up on channel 0 at about -72 kHz.
pub fn true_channel(tuned: usize, offset_hz: f64, sample_rate: f64) -> (usize, f64) {
    const REACH: usize = 2; // further away, foldings get too close to each other
    let mut best = (tuned, offset_hz);
    for ch in tuned.saturating_sub(REACH)..=(tuned + REACH).min(N_HOPS - 1) {
        let distance = f64::from(US_CHANNELS[ch]) - f64::from(US_CHANNELS[tuned]);
        let folded = distance - (distance / sample_rate).round() * sample_rate;
        let rest = offset_hz - folded;
        if rest.abs() < best.1.abs() {
            best = (ch, rest);
        }
    }
    best
}
