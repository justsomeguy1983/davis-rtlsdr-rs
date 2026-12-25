//! Offline checks: known packets, and a synthetic signal through the demodulator.

use crate::demod::{Demod, Iq, FS, SPS, SYNC};
use crate::protocol::{crc16_ccitt, decode, hex};
use std::f64::consts::TAU;

/// Real captures quoted in rtldavis / weewx-rtldavis.
const VECTORS: [[u8; 8]; 5] = [
    [0x48, 0x02, 0x59, 0xFF, 0xC1, 0x00, 0x4F, 0x9B],
    [0x80, 0x00, 0x00, 0x33, 0x8D, 0x00, 0x25, 0x11],
    [0x50, 0x00, 0x00, 0xFF, 0x75, 0x00, 0x48, 0x5B],
    [0x91, 0x00, 0xDB, 0x00, 0x03, 0x0E, 0x89, 0x85],
    [0xE0, 0x00, 0x00, 0x4E, 0x05, 0x00, 0x72, 0x61],
];

const PAYLOADS: [[u8; 6]; 3] = [
    [0x80, 0x05, 0x80, 0x2D, 0x5A, 0x00],
    [0xA0, 0x05, 0x80, 0xE2, 0x3B, 0x00],
    [0x90, 0x05, 0x80, 0x12, 0x05, 0x40],
];

const OFFSET_HZ: f64 = 12e3;

pub fn with_crc(p: [u8; 6]) -> [u8; 8] {
    let c = crc16_ccitt(&p).to_be_bytes();
    [p[0], p[1], p[2], p[3], p[4], p[5], c[0], c[1]]
}

/// Small deterministic generator (xorshift64*), enough for test noise.
struct Rng(u64);

impl Rng {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    /// Two independent standard normal values.
    fn normal_pair(&mut self) -> (f64, f64) {
        let r = (-2.0 * self.uniform().ln()).sqrt();
        let (s, c) = (TAU * self.uniform()).sin_cos();
        (r * c, r * s)
    }
}

/// A GFSK capture as the dongle would see it.
pub fn synth(packets: &[[u8; 8]], offset_hz: f64, snr_db: f64) -> Vec<Iq> {
    let reach = 2 * SPS as i64;
    let mut pulse: Vec<f64> = (-reach..=reach)
        .map(|i| (-0.5 * (i as f64 / SPS as f64 / 0.4).powi(2)).exp())
        .collect();
    let total: f64 = pulse.iter().sum();
    pulse.iter_mut().for_each(|x| *x /= total);

    let gap = FS / 20;
    let mut clean = vec![(0.0, 0.0); gap];
    let mut phase = 1.0f64;
    for packet in packets {
        let mut bits: Vec<bool> = (0..32).map(|i| i % 2 == 0).collect();
        bits.extend((0..16).rev().map(|i| (SYNC >> i) & 1 == 1));
        bits.extend(packet.iter().flat_map(|&b| (0..8).map(move |i| (b >> i) & 1 == 1)));
        bits.extend((0..8).map(|i| i % 2 == 0));
        let level = |i: i64| match usize::try_from(i).ok().and_then(|i| bits.get(i / SPS)) {
            Some(true) => 1.0,
            Some(false) => -1.0,
            None => 0.0,
        };
        for i in 0..(bits.len() * SPS) as i64 {
            let shaped: f64 = (-reach..=reach).zip(&pulse).map(|(k, g)| g * level(i + k)).sum();
            phase += TAU * (shaped * 9600.0 - FS as f64 / 4.0 + offset_hz) / FS as f64;
            clean.push((phase.cos(), phase.sin()));
        }
        clean.resize(clean.len() + gap, (0.0, 0.0));
    }

    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let sigma = 10f64.powf(-snr_db / 20.0) / 2f64.sqrt();
    clean
        .into_iter()
        .map(|(re, im)| {
            let (a, b) = rng.normal_pair();
            Iq { re: (re + sigma * a) as f32, im: (im + sigma * b) as f32 }
        })
        .collect()
}

fn receive(iq: &[Iq], chunk: usize) -> (Vec<[u8; 8]>, f64) {
    let mut demod = Demod::new();
    let got = iq.chunks(chunk).flat_map(|c| demod.process(c)).map(|p| p.data).collect();
    (got, demod.afc_hz)
}

pub fn run() -> bool {
    let mut ok = true;
    for v in VECTORS {
        let good = crc16_ccitt(&v) == 0;
        ok &= good;
        println!("CRC {}: {}  {}", hex(&v), if good { "ok" } else { "FAIL" }, describe(&v));
    }
    let sent = PAYLOADS.map(with_crc);
    let (got, afc) = receive(&synth(&sent, OFFSET_HZ, 15.0), 16384);
    for p in sent {
        let hit = got.contains(&p);
        ok &= hit;
        println!("Demod {}: {}  {}", hex(&p), if hit { "ok" } else { "MISSED" }, describe(&p));
    }
    println!("AFC converged to {afc:.0} Hz (injected offset {OFFSET_HZ:.0} Hz)");
    println!("SELFTEST {}", if ok { "PASS" } else { "FAIL" });
    ok
}

fn describe(p: &[u8; 8]) -> String {
    let m = decode(p, false);
    let fields: Vec<String> = m.fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("ID{} type {} {}", m.id, m.kind, fields.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{true_channel, Value, HOP_PATTERN, N_HOPS};

    fn field(p: [u8; 8], name: &str) -> Option<Value> {
        decode(&p, false).fields.into_iter().find(|(k, _)| *k == name).map(|(_, v)| v)
    }

    #[test]
    fn known_packets_pass_crc() {
        for v in VECTORS {
            assert_eq!(crc16_ccitt(&v), 0);
        }
    }

    #[test]
    fn hop_pattern_visits_every_channel_once() {
        let mut seen = HOP_PATTERN;
        seen.sort_unstable();
        assert!(seen.iter().copied().eq(0..N_HOPS));
    }

    #[test]
    fn decodes_live_packets() {
        // received from a real ISS, values as decoded by the Python version
        let temp = [0x80, 0x04, 0xF9, 0x18, 0x1B, 0x00, 0x04, 0x57];
        assert_eq!(crc16_ccitt(&temp), 0);
        assert_eq!(field(temp, "temp_f"), Some(Value::Float(38.5)));
        assert_eq!(field(temp, "wind_dir_deg"), Some(Value::Float(344.2)));
        assert_eq!(field(temp, "wind_speed_mph"), Some(Value::Int(4)));
        let hum = [0xA0, 0x02, 0xF2, 0xAB, 0x29, 0x00, 0x26, 0x9D];
        assert_eq!(field(hum, "humidity_pct"), Some(Value::Float(68.3)));
        let rain = [0xE0, 0x04, 0x03, 0x45, 0x01, 0x05, 0x0C, 0x2B];
        assert_eq!(field(rain, "rain_count"), Some(Value::Int(69)));
    }

    #[test]
    fn recognizes_packets_leaked_from_nearby_channels() {
        // offsets measured on a real recording of channel 0
        for (offset, sent_on) in [(-60980.0, 2), (-62444.0, 2), (4368.0, 0), (9062.0, 0)] {
            let (ch, rest) = true_channel(0, offset, FS as f64);
            assert_eq!(ch, sent_on, "offset {offset}");
            assert!((0.0..12e3).contains(&rest), "offset {offset} leaves {rest}");
        }
        assert_eq!(true_channel(50, 62444.0, FS as f64).0, 48); // mirrored, at the band edge
    }

    #[test]
    fn negative_temperature() {
        // -5.0 F = -50 = 0xFCE in 12 bits, digital flag set
        assert_eq!(field([0x80, 0, 0, 0xFC, 0xE8, 0, 0, 0], "temp_f"), Some(Value::Float(-5.0)));
    }

    #[test]
    fn demodulates_at_any_chunk_size_and_offset() {
        let sent = PAYLOADS.map(with_crc);
        for offset in [-40e3, -12e3, 0.0, 12e3, 40e3] {
            let iq = synth(&sent, offset, 15.0);
            for chunk in [16384, 16000, 20011] {
                assert_eq!(receive(&iq, chunk).0, sent, "offset {offset}, chunk {chunk}");
            }
        }
    }

    #[test]
    fn noise_gives_no_packets() {
        let iq = synth(&[], 0.0, 0.0).repeat(20);
        assert!(receive(&iq, 16384).0.is_empty());
    }
}
