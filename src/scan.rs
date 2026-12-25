//! `--scan`: list every Davis station heard on one channel.
//!
//! All IDs use the same hop sequence and differ only in packet interval, so each
//! one visits any given channel once per cycle of 51 packets. Listening on one
//! channel for the longest cycle (ID 8) gives every station in range a chance.

use crate::demod::{Demod, Iq};
use crate::protocol::{decode, Value, N_HOPS};
use crate::state::State;
use crate::table::describe;
use std::collections::BTreeMap;

/// The longest hop cycle, plus a little slack, in seconds.
pub const SCAN_SECS: f64 = N_HOPS as f64 * 48.0 / 16.0 + 3.0;

struct Station {
    packets: u32,
    snr_db: f64,
    battery_low: bool,
    /// Latest value of each reading, in the order first heard.
    readings: Vec<(&'static str, Value)>,
}

pub struct Scan {
    demod: Demod,
    vue: bool,
    /// Tells which stations are known to be a Vue.
    known: State,
    found: BTreeMap<u8, Station>,
}

impl Scan {
    pub fn new(vue: bool, known: State) -> Self {
        Scan { demod: Demod::new(), vue, known, found: BTreeMap::new() }
    }

    /// Feed samples; returns the IDs heard for the first time.
    pub fn feed(&mut self, iq: &[Iq]) -> Vec<u8> {
        let mut new = Vec::new();
        for pkt in self.demod.process(iq) {
            // The next packet may come from another station, or leak in from
            // another channel, at a very different frequency offset.
            self.demod.unlock();
            let sender = (pkt.data[0] & 7) + 1;
            let msg = decode(&pkt.data, self.vue || self.known.is_vue(sender));
            let station = self.found.entry(msg.id).or_insert_with(|| {
                new.push(msg.id);
                Station { packets: 0, snr_db: f64::MIN, battery_low: false, readings: Vec::new() }
            });
            station.packets += 1;
            station.snr_db = station.snr_db.max(pkt.snr_db);
            station.battery_low = msg.battery_low;
            for (key, value) in msg.fields {
                match station.readings.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => slot.1 = value,
                    None => station.readings.push((key, value)),
                }
            }
        }
        new
    }

    pub fn report(&self) -> Vec<String> {
        if self.found.is_empty() {
            return vec![
                "No Davis stations heard. Check the antenna, try --gain 40, and note that \
                 only US 902-928 MHz stations can be received."
                    .into(),
            ];
        }
        let mut out = vec![
            " ID  Signal  Packets  Battery  Readings".to_string(),
            " --  ------  -------  -------  --------".to_string(),
        ];
        for (id, s) in &self.found {
            let readings: Vec<String> =
                s.readings.iter().filter_map(|(k, v)| describe(k, v)).collect();
            out.push(format!(
                " {id:>2}  {:>3.0} dB  {:>7}  {:>7}  {}",
                s.snr_db,
                s.packets,
                if s.battery_low { "LOW" } else { "OK" },
                readings.join(", ")
            ));
        }
        out.push(String::new());
        out.push("To follow a station, use its ID, for example:".into());
        if let Some(id) = self.found.iter().max_by(|a, b| a.1.snr_db.total_cmp(&b.1.snr_db)) {
            out.push(format!("  davis-rtlsdr --id {} --table", id.0));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selftest::{synth, with_crc};

    #[test]
    fn finds_several_stations_at_different_offsets() {
        // ID 1 leaking in from channel 2, then ID 3, then ID 1 on this channel
        let temp = [0x80, 0x05, 0x80, 0x2D, 0x5A, 0x00];
        let other = [0x82, 0x03, 0x40, 0x2D, 0x5A, 0x00];
        let hum = [0xA0, 0x07, 0x80, 0xE2, 0x3B, 0x00];
        let mut scan = Scan::new(false, State::default());
        let mut new = Vec::new();
        for (packet, offset) in [(temp, -62e3), (other, -5e3), (hum, 9e3)] {
            let iq = synth(&[with_crc(packet)], offset, 20.0);
            for chunk in iq.chunks(16384) {
                new.extend(scan.feed(chunk));
            }
        }
        assert_eq!(new, [1, 3]);
        assert_eq!(scan.found[&1].packets, 2);
        assert_eq!(scan.found[&3].packets, 1);
        let report = scan.report().join("\n");
        assert!(report.contains("72.5 °F") && report.contains("99.4 %"), "{report}");
        assert!(report.contains("7 mph"), "latest wind speed is shown: {report}");
    }

    #[test]
    fn reports_when_nothing_is_heard() {
        assert!(Scan::new(false, State::default()).report()[0].starts_with("No Davis stations"));
    }
}
