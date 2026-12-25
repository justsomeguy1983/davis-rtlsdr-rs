//! Streaming GFSK demodulator with automatic frequency correction.

use crate::protocol::crc16_ccitt;
use std::f64::consts::{PI, TAU};
use std::ops::Range;
use std::time::{Duration, Instant};

pub const BITRATE: usize = 19200;
pub const SPS: usize = 14; // samples per symbol
pub const FS: usize = BITRATE * SPS; // 268800 S/s, a valid RTL-SDR rate
pub const SYNC: u16 = 0xCB89;
const SYNC_BITS: usize = 16;
const PKT_BITS: usize = 80; // 16 sync + 64 data
pub const PKT_SAMPLES: usize = PKT_BITS * SPS;
const MAX_AFC_HZ: f64 = 80e3;

/// 9-tap low-pass FIR (same taps as rtldavis).
#[rustfmt::skip]
const FIR: [f32; 9] = [
    0.017682261285, 0.048171339939, 0.122424706672,
    0.197408519126, 0.228626345955, 0.197408519126,
    0.122424706672, 0.048171339939, 0.017682261285,
];

#[derive(Clone, Copy, Debug, Default)]
pub struct Iq {
    pub re: f32,
    pub im: f32,
}

impl Iq {
    pub fn from_u8(re: u8, im: u8) -> Self {
        Iq { re: f32::from(re) / 127.5 - 1.0, im: f32::from(im) / 127.5 - 1.0 }
    }

    pub fn power(self) -> f32 {
        self.re * self.re + self.im * self.im
    }

    fn mul(self, o: Iq) -> Iq {
        Iq { re: self.re * o.re - self.im * o.im, im: self.re * o.im + self.im * o.re }
    }

    /// Phase advance from `prev` to `self`, in radians.
    fn phase_from(self, prev: Iq) -> f32 {
        let p = self.mul(Iq { re: prev.re, im: -prev.im });
        p.im.atan2(p.re)
    }
}

pub fn median(values: &[f32]) -> f32 {
    if values.is_empty() {
        return f32::NAN;
    }
    let mut v = values.to_vec();
    let mid = v.len() / 2;
    *v.select_nth_unstable_by(mid, f32::total_cmp).1
}

#[derive(Clone, Debug)]
pub struct Packet {
    /// Absolute sample index of the first sync bit.
    pub abs_idx: i64,
    pub data: [u8; 8],
    pub freq_err_hz: f64,
    /// Carrier offset from the tuned channel, including the correction applied.
    pub offset_hz: f64,
    /// Strength over the noise floor.
    pub snr_db: f64,
}

/// Counters for the status line; the receiver takes and resets them.
#[derive(Default)]
pub struct Diagnostics {
    pub n_sync: u32,
    pub n_crc_fail: u32,
    /// Most recent payloads that failed the CRC.
    pub bad: Vec<[u8; 8]>,
    /// Coarse frequency jumps applied, in Hz.
    pub coarse: Vec<f64>,
}

#[derive(Default)]
pub struct Demod {
    /// Samples consumed so far.
    pub n: i64,
    pub afc_hz: f64,
    pub diag: Diagnostics,
    /// Mixed-down samples kept from earlier chunks, so packets may span chunks.
    tail: Vec<Iq>,
    phase: f64,
    /// Sync positions below this were already examined.
    checked_abs: i64,
    /// Recent packets, for de-duplication.
    recent: Vec<(i64, [u8; 8])>,
    /// Coarse frequency search is skipped until then.
    locked_until: Option<Instant>,
}

impl Demod {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the next chunk of samples; returns the packets completed by it.
    pub fn process(&mut self, iq: &[Iq]) -> Vec<Packet> {
        let saved = (self.tail.clone(), self.n, self.phase, self.checked_abs);
        let mixed = self.mix(iq);
        let mut pkts = self.search(&mixed);
        let locked = self.locked_until.is_some_and(|t| Instant::now() < t);
        if pkts.is_empty() && !locked {
            // Nothing decoded and not locked: if the chunk holds a burst, estimate
            // its offset from the unfiltered discriminator and try once more.
            if let Some(est) = coarse_offset(&mixed) {
                (self.tail, self.n, self.phase, self.checked_abs) = saved;
                self.adjust_afc(est);
                self.diag.coarse.push(est);
                let mixed = self.mix(iq);
                pkts = self.search(&mixed);
            }
        }
        if !pkts.is_empty() {
            self.locked_until = Some(Instant::now() + Duration::from_secs(300));
        }
        pkts
    }

    /// Forget the frequency lock, so the next burst may be found at any offset.
    pub fn unlock(&mut self) {
        self.afc_hz = 0.0;
        self.locked_until = None;
    }

    fn adjust_afc(&mut self, delta_hz: f64) {
        self.afc_hz = (self.afc_hz + delta_hz).clamp(-MAX_AFC_HZ, MAX_AFC_HZ);
    }

    /// Shift by +FS/4 and remove the residual offset (AFC).
    fn mix(&mut self, iq: &[Iq]) -> Vec<Iq> {
        let step = -TAU * self.afc_hz / FS as f64;
        let out = iq
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let quarter = match (self.n + i as i64) & 3 {
                    0 => s,
                    1 => Iq { re: -s.im, im: s.re },
                    2 => Iq { re: -s.re, im: -s.im },
                    _ => Iq { re: s.im, im: -s.re },
                };
                let (sin, cos) = (self.phase + step * i as f64).sin_cos();
                quarter.mul(Iq { re: cos as f32, im: sin as f32 })
            })
            .collect();
        self.phase = (self.phase + step * iq.len() as f64).rem_euclid(TAU);
        out
    }

    fn search(&mut self, mixed: &[Iq]) -> Vec<Packet> {
        let base = self.n - self.tail.len() as i64; // absolute index of buf[0]
        let mut buf = std::mem::take(&mut self.tail);
        buf.extend_from_slice(mixed);
        self.n += mixed.len() as i64;
        self.tail = buf[buf.len().saturating_sub(PKT_SAMPLES + 64)..].to_vec();

        let disc = discriminate(&buf);
        if disc.len() <= PKT_SAMPLES {
            return Vec::new();
        }
        let last = disc.len() - PKT_SAMPLES; // starts below this have a full packet
        let first = (self.checked_abs - base).clamp(0, last as i64) as usize;
        let mut runs = sync_runs(&disc, first..last);
        self.checked_abs = base + last as i64;
        // A run at the end may continue into the next chunk: look at it again then.
        if runs.last().is_some_and(|r| r.end > last - SPS) {
            if let Some(r) = runs.pop() {
                self.checked_abs = base + r.start as i64;
            }
        }
        if runs.is_empty() {
            return Vec::new();
        }

        let power: Vec<f32> = buf.iter().map(|s| s.power()).collect();
        let floor = median(&power) + 1e-12;
        let mut pkts = Vec::new();
        for run in runs {
            // Skip matches without real RF behind them. Noise matches the sync word
            // several times a second, and now and then even passes the CRC.
            let span = &power[run.start..run.start + PKT_SAMPLES];
            let strength = span.iter().sum::<f32>() / PKT_SAMPLES as f32 / floor;
            if strength < 4.0 {
                continue;
            }
            self.diag.n_sync += 1;

            // Matches come in runs around the symbol centre: try from the middle out.
            let mid = run.start + run.len() / 2;
            let mut starts: Vec<usize> = run.collect();
            starts.sort_by_key(|&p| p.abs_diff(mid));
            starts.truncate(7);
            let mut found = None;
            let mut last_bad = [0u8; 8];
            for &p in &starts {
                let (data, carrier) = slice_packet(&disc, p);
                if crc16_ccitt(&data) == 0 && data[..6].iter().any(|&b| b != 0) {
                    found = Some((p, data, carrier));
                    break;
                }
                last_bad = data;
            }
            let Some((p, data, carrier)) = found else {
                self.diag.n_crc_fail += 1;
                if self.diag.bad.len() == 5 {
                    self.diag.bad.remove(0);
                }
                self.diag.bad.push(last_bad);
                continue;
            };

            let abs_idx = base + p as i64;
            let same = |&(a, d): &(i64, [u8; 8])| {
                (abs_idx - a).abs() < PKT_SAMPLES as i64 && d == data
            };
            if self.recent.iter().any(same) {
                continue;
            }
            self.recent.retain(|&(a, _)| abs_idx - a < FS as i64);
            self.recent.push((abs_idx, data));
            let freq_err_hz = carrier * FS as f64 / TAU;
            let offset_hz = self.afc_hz + freq_err_hz;
            let snr_db = 10.0 * f64::from(strength).log10();
            self.adjust_afc(0.5 * freq_err_hz);
            pkts.push(Packet { abs_idx, data, freq_err_hz, offset_hz, snr_db });
        }
        pkts
    }
}

/// Low-pass filter, then FM discriminator in rad/sample (+ = higher frequency).
fn discriminate(buf: &[Iq]) -> Vec<f32> {
    let filtered: Vec<Iq> = buf
        .windows(FIR.len())
        .map(|w| {
            w.iter().zip(FIR).fold(Iq::default(), |acc, (s, t)| Iq {
                re: acc.re + s.re * t,
                im: acc.im + s.im * t,
            })
        })
        .collect();
    filtered.windows(2).map(|w| w[1].phase_from(w[0])).collect()
}

/// Runs of consecutive start positions at which the sync word matches.
///
/// The slicing threshold is the mean over the 16 sync symbols. The sync word has
/// 8 ones and 8 zeros, so at a true sync this equals the carrier offset, and it
/// works even when that offset is larger than the FSK deviation.
fn sync_runs(disc: &[f32], starts: Range<usize>) -> Vec<Range<usize>> {
    const W: usize = SYNC_BITS * SPS;
    let mut runs: Vec<Range<usize>> = Vec::new();
    if starts.is_empty() {
        return runs;
    }
    let mut sum: f64 = disc[starts.start..starts.start + W].iter().map(|&x| f64::from(x)).sum();
    for i in starts {
        let thr = (sum / W as f64) as f32;
        let hit = (0..SYNC_BITS).all(|k| {
            let bit = (SYNC >> (SYNC_BITS - 1 - k)) & 1 == 1;
            (disc[i + k * SPS] > thr) == bit
        });
        if hit {
            match runs.last_mut() {
                Some(r) if r.end == i => r.end = i + 1,
                _ => runs.push(i..i + 1),
            }
        }
        sum += f64::from(disc[i + W]) - f64::from(disc[i]);
    }
    runs
}

/// Payload bytes for a sync word at `p`, and the carrier offset in rad/sample.
fn slice_packet(disc: &[f32], p: usize) -> ([u8; 8], f64) {
    let symbol = |k: usize| f64::from(disc[p + k * SPS]);
    let carrier = (0..SYNC_BITS).map(symbol).sum::<f64>() / SYNC_BITS as f64;
    let mut data = [0u8; 8];
    for k in 0..PKT_BITS - SYNC_BITS {
        // bytes are sent least significant bit first
        data[k / 8] |= u8::from(symbol(SYNC_BITS + k) > carrier) << (k % 8);
    }
    (data, carrier)
}

/// Frequency offset of a burst in the chunk, if there is one worth correcting.
fn coarse_offset(x: &[Iq]) -> Option<f64> {
    const W: usize = 4 * SPS;
    if x.len() < W {
        return None;
    }
    let mut cumulative = Vec::with_capacity(x.len() + 1);
    let mut sum = 0.0f64;
    cumulative.push(sum);
    for s in x {
        sum += f64::from(s.power());
        cumulative.push(sum);
    }
    let smooth: Vec<f32> = (0..x.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(W / 2), (i + W / 2).min(x.len()));
            ((cumulative[b] - cumulative[a]) / W as f64) as f32
        })
        .collect();
    let limit = 4.0 * median(&smooth);
    if smooth.iter().filter(|&&p| p > limit).count() < 60 * SPS {
        return None;
    }
    let (mut total, mut count) = (0.0f64, 0usize);
    for i in 1..x.len() {
        if smooth[i] > limit {
            total += f64::from(x[i].phase_from(x[i - 1]));
            count += 1;
        }
    }
    let est = total / count.max(1) as f64 * FS as f64 / (2.0 * PI);
    (est.abs() >= 3e3).then_some(est) // below that it is close enough already
}
