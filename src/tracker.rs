//! Follows a station through its hop sequence, and finds it again when lost.
//!
//! Searching: stay on one channel until a packet arrives. That packet gives the
//! station's place in the hop sequence and its timing.
//! Following: hop along, one channel per packet interval, also across missed
//! packets. A returning signal is then caught at once. After too many misses our
//! place in the sequence is probably wrong, so search again.

use crate::protocol::{true_channel, HOP_PATTERN, N_HOPS};

/// Seconds a packet may be off its expected time.
pub const WINDOW: f64 = 0.30;
/// Misses in a row that end a lock which no second packet has confirmed yet.
/// From here on, a packet at an unexpected time may also start a new lock.
const DOUBTFUL_MISSES: u32 = 3;
/// How far to move along the hop sequence when a channel stays silent.
const SEARCH_STEP: usize = 7;

/// Seconds between packets of a station.
pub fn packet_interval(id: u8) -> f64 {
    f64::from(40 + u32::from(id)) / 16.0
}

/// What a received packet turned out to be.
#[derive(Debug, PartialEq)]
pub enum Heard {
    /// From our station, on schedule.
    Expected,
    /// From our station, which we now start to follow.
    Found {
        /// The channel it was really sent on, if it leaked into ours.
        leaked_from: Option<usize>,
        /// The dongle's frequency error on that channel.
        error_hz: f64,
    },
    OtherStation,
    /// Has our station's ID but came at the wrong time (by this many seconds).
    OffSchedule(f64),
}

/// What changed because no packet came. All of these need a retune.
#[derive(Debug, PartialEq)]
pub enum Timeout {
    Missed,
    /// The packet that started this lock was not what it seemed.
    WrongLock,
    /// Too many misses: searching again.
    Lost,
    /// Nothing heard on this channel for a full cycle: trying another one.
    NextChannel,
}

pub struct Tracker {
    /// ID asked for; None follows the first station heard.
    wanted: Option<u8>,
    /// The station we follow, once known.
    id: Option<u8>,
    /// Whether `id` was confirmed by a second packet at some time.
    id_confirmed: bool,
    seq: usize,
    /// When the next packet is due; None while searching.
    due: Option<f64>,
    misses: u32,
    max_missed: u32,
    /// A second packet arrived where this lock predicted it.
    confirmed: bool,
    /// Place in the sequence where we searched before this lock.
    parked: usize,
    wrong_locks: u32,
    search_start: f64,
    sample_rate: f64,
}

impl Tracker {
    pub fn new(wanted: Option<u8>, max_missed: u32, sample_rate: f64) -> Self {
        Tracker {
            wanted,
            id: wanted,
            id_confirmed: false,
            seq: 0,
            due: None,
            misses: 0,
            max_missed,
            confirmed: false,
            parked: 0,
            wrong_locks: 0,
            search_start: 0.0,
            sample_rate,
        }
    }

    pub fn id(&self) -> Option<u8> {
        self.id
    }

    pub fn channel(&self) -> usize {
        HOP_PATTERN[self.seq % N_HOPS]
    }

    pub fn is_following(&self) -> bool {
        self.due.is_some()
    }

    /// Expected packets missed in a row.
    pub fn misses(&self) -> u32 {
        self.misses
    }

    pub fn is_confirmed(&self) -> bool {
        self.confirmed
    }

    /// Longest time for the station to come by the channel we search on; without
    /// a known ID, that of the slowest one.
    pub fn cycle(&self) -> f64 {
        N_HOPS as f64 * packet_interval(self.id.unwrap_or(8))
    }

    /// A packet was received at time `t`, `offset_hz` away from our channel.
    /// Retune after `Expected` and `Found`.
    pub fn packet(&mut self, id: u8, t: f64, offset_hz: f64) -> Heard {
        let ours = *self.id.get_or_insert(id);
        if id != ours {
            return Heard::OtherStation;
        }
        let heard = match self.due {
            Some(due) if (t - due).abs() <= WINDOW => {
                self.confirmed = true;
                self.id_confirmed = true;
                self.wrong_locks = 0;
                Heard::Expected
            }
            // A station is punctual: this is noise that passed the CRC, or another
            // station with the same ID. Hopping on it would lose ours.
            Some(due) if self.misses < DOUBTFUL_MISSES => return Heard::OffSchedule(t - due),
            // Searching, or missing packets so that our timing may be what is wrong.
            _ => self.start_lock(offset_hz),
        };
        self.misses = 0;
        self.due = Some(t + packet_interval(ours));
        self.seq += 1;
        heard
    }

    fn start_lock(&mut self, offset_hz: f64) -> Heard {
        self.confirmed = false;
        self.parked = self.seq;
        // Every other try takes the channel at face value, in case the dongle's own
        // frequency error is so large that it looks like a leak.
        let tuned = self.channel();
        let (sent_on, error_hz) = match self.wrong_locks % 2 {
            0 => true_channel(tuned, offset_hz, self.sample_rate),
            _ => (tuned, offset_hz),
        };
        self.seq = HOP_PATTERN.iter().position(|&c| c == sent_on).unwrap_or(self.seq);
        Heard::Found { leaked_from: (sent_on != tuned).then_some(sent_on), error_hz }
    }

    /// Call regularly with the current time.
    pub fn tick(&mut self, now: f64) -> Option<Timeout> {
        let Some(due) = self.due else {
            if now - self.search_start < self.cycle() + 2.0 * WINDOW {
                return None;
            }
            self.seq += SEARCH_STEP;
            self.search_start = now;
            return Some(Timeout::NextChannel);
        };
        if now <= due + WINDOW {
            return None;
        }
        self.misses += 1;
        if !self.confirmed && self.misses >= DOUBTFUL_MISSES {
            self.wrong_locks += 1;
            self.seq = self.parked;
            if !self.id_confirmed {
                self.id = self.wanted; // may have been noise: take any station again
            }
            self.search(now);
            return Some(Timeout::WrongLock);
        }
        if self.misses > self.max_missed {
            self.search(now);
            return Some(Timeout::Lost);
        }
        self.due = Some(due + packet_interval(self.id.unwrap_or(1)));
        self.seq += 1;
        Some(Timeout::Missed)
    }

    fn search(&mut self, now: f64) {
        self.due = None;
        self.misses = 0;
        self.search_start = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::US_CHANNELS;

    const FS: f64 = 268_800.0;
    const IV: f64 = 2.5625; // ID 1
    const CYCLE: f64 = 51.0 * IV;

    /// A station seen through a dongle that also hears leaks two channels away.
    struct Sim {
        tracker: Tracker,
        now: f64,
        next_tx: f64,
        hop: usize,
        /// Times at which a packet was followed on schedule.
        good: Vec<f64>,
        lost: u32,
    }

    impl Sim {
        fn new(hop: usize) -> Self {
            let tracker = Tracker::new(None, 12, FS);
            Sim { tracker, now: 0.0, next_tx: 1.0, hop, good: Vec::new(), lost: 0 }
        }

        /// Run for `secs`; `hears` tells whether a packet on a channel gets through.
        fn run(&mut self, secs: f64, mut hears: impl FnMut(usize) -> bool) {
            let end = self.now + secs;
            while self.now < end {
                self.now += 0.061;
                if self.now >= self.next_tx {
                    let (sent, tuned) = (HOP_PATTERN[self.hop % N_HOPS], self.tracker.channel());
                    if matches!(sent.abs_diff(tuned), 0 | 2) && hears(sent) {
                        let d = f64::from(US_CHANNELS[sent]) - f64::from(US_CHANNELS[tuned]);
                        let offset = d - (d / FS).round() * FS + 9e3;
                        if self.tracker.packet(1, self.next_tx, offset) == Heard::Expected {
                            self.good.push(self.next_tx);
                        }
                    }
                    self.next_tx += IV;
                    self.hop += 1;
                }
                if self.tracker.tick(self.now) == Some(Timeout::Lost) {
                    self.lost += 1;
                }
            }
        }

        /// Seconds from `since` until packets were followed again.
        fn delay(&self, since: f64) -> f64 {
            self.good.iter().find(|&&t| t > since).map_or(f64::INFINITY, |t| t - since)
        }
    }

    #[test]
    fn finds_the_station_from_any_starting_point_and_misses_nothing() {
        for hop in 0..N_HOPS {
            let mut s = Sim::new(hop);
            s.run(600.0, |_| true);
            let first = s.delay(0.0);
            assert!(first < CYCLE + 2.0 * IV, "hop {hop}: {first}");
            let expected = ((600.0 - first) / IV) as usize;
            assert!(s.good.len() >= expected, "hop {hop}: {} of {expected}", s.good.len());
        }
    }

    #[test]
    fn short_outage_is_bridged_without_searching() {
        let mut s = Sim::new(0);
        s.run(200.0, |_| true);
        s.run(25.0, |_| false);
        let back = s.now;
        s.run(60.0, |_| true);
        assert!(s.delay(back) < 2.0 * IV, "{}", s.delay(back));
        assert_eq!(s.lost, 0);
    }

    #[test]
    fn recovers_after_a_long_outage() {
        for hop in 0..N_HOPS {
            let mut s = Sim::new(hop);
            s.run(200.0, |_| true);
            s.run(1800.0, |_| false);
            let back = s.now;
            s.run(400.0, |_| true);
            assert!(s.delay(back) < 2.0 * CYCLE, "hop {hop}: {}", s.delay(back));
        }
    }

    #[test]
    fn recovers_when_the_station_restarts_elsewhere_in_the_sequence() {
        for jump in 1..N_HOPS {
            for shift in [0.0, 0.2, 1.3] {
                let mut s = Sim::new(0);
                s.run(200.0, |_| true);
                s.hop += jump;
                s.next_tx += shift;
                let since = s.now;
                s.run(500.0, |_| true);
                let delay = s.delay(since);
                assert!(delay < 13.0 * IV + CYCLE + 5.0, "jump {jump}, shift {shift}: {delay}");
                assert!(s.now - s.good.last().unwrap() < 2.0 * IV);
            }
        }
    }

    #[test]
    fn stays_on_a_station_that_is_mostly_lost_in_noise() {
        let mut s = Sim::new(0);
        s.run(200.0, |_| true);
        let mut n = 0;
        s.run(2000.0, |_| {
            n += 1;
            n % 4 == 0
        });
        assert_eq!(s.lost, 0);
    }

    #[test]
    fn a_blocked_search_channel_is_left() {
        // channel 0 and the channel leaking into it never get through
        let mut s = Sim::new(5);
        s.run(3.5 * CYCLE, |ch| ch != 0 && ch != 2);
        assert!(s.delay(0.0) < 3.0 * CYCLE, "{}", s.delay(0.0));
    }

    #[test]
    fn false_packets_do_not_disturb_a_good_lock() {
        let mut s = Sim::new(0);
        s.run(200.0, |_| true);
        let before = s.tracker.channel();
        let t = s.good.last().unwrap() + 1.03; // as seen on the air
        assert!(matches!(s.tracker.packet(1, t, 0.0), Heard::OffSchedule(_)));
        assert_eq!(s.tracker.packet(4, t, 0.0), Heard::OtherStation);
        assert_eq!(s.tracker.channel(), before);
        let (n, since) = (s.good.len(), s.now);
        s.run(100.0, |_| true);
        assert!(s.good.len() - n >= ((s.now - since) / IV) as usize);
    }

    #[test]
    fn a_false_first_packet_does_not_fix_the_station_id() {
        let mut t = Tracker::new(None, 12, FS);
        t.packet(5, 10.0, 0.0);
        assert_eq!(t.id(), Some(5));
        let mut now = 10.0;
        while t.is_following() {
            now += 0.1;
            t.tick(now);
        }
        assert_eq!(t.id(), None);
        assert!(now < 25.0, "{now}");
    }
}
