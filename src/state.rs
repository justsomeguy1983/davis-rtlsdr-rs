//! What is remembered about each station between runs: its model and today's rain.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// How often to save when only the time of the last rain packet changed.
const SAVE_SECS: f64 = 600.0;
/// Longest silence across midnight after which rain still counts for the new day.
const MIDNIGHT_GAP_SECS: f64 = 1800.0;

#[derive(Clone, Debug, PartialEq)]
struct Rain {
    /// The station's own counter, which rolls over at 128.
    count: i64,
    /// Local date that `tips` belongs to.
    day: String,
    tips: i64,
    /// Unix time of the last rain packet.
    seen: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Station {
    vue: bool,
    rain: Option<Rain>,
}

#[derive(Default)]
pub struct State {
    path: Option<PathBuf>,
    stations: BTreeMap<u8, Station>,
    changed: bool,
    saved_at: f64,
}

/// `$XDG_STATE_HOME/davis-rtlsdr/stations`, by default under `~/.local/state`.
pub fn default_path() -> Option<PathBuf> {
    let dir = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = dir("XDG_STATE_HOME").or_else(|| dir("HOME").map(|h| h.join(".local/state")))?;
    Some(base.join("davis-rtlsdr").join("stations"))
}

impl State {
    /// Load from `path`; a missing file is an empty state.
    pub fn load(path: Option<PathBuf>) -> Result<Self, String> {
        let mut state = State { path, ..State::default() };
        if let Some(path) = &state.path {
            match std::fs::read_to_string(path) {
                Ok(text) => state.stations = parse(&text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        Ok(state)
    }

    pub fn is_vue(&self, id: u8) -> bool {
        self.stations.get(&id).is_some_and(|s| s.vue)
    }

    pub fn set_vue(&mut self, id: u8) {
        self.stations.entry(id).or_default().vue = true;
        self.changed = true;
    }

    /// Bucket tips on `day`, or None if no rain packet was ever received.
    pub fn tips_on(&self, id: u8, day: &str) -> Option<i64> {
        let rain = self.stations.get(&id)?.rain.as_ref()?;
        Some(if rain.day == day { rain.tips } else { 0 })
    }

    /// Take in the station's rain counter, received at Unix time `now` on local
    /// date `day`. Returns the tips since the previous count, also across runs.
    pub fn rain(&mut self, id: u8, count: i64, now: f64, day: &str) -> i64 {
        let slot = &mut self.stations.entry(id).or_default().rain;
        let Some(old) = slot else {
            *slot = Some(Rain { count, day: day.into(), tips: 0, seen: now });
            self.changed = true;
            return 0;
        };
        let silence = (now - old.seen).max(0.0);
        let mut tips = (count - old.count).rem_euclid(128);
        // More than the heaviest rain could bring (over 10 in/h): the station was
        // restarted, which resets its counter, or the packet was garbage.
        if tips as f64 > 5.0 + 0.3 * silence {
            tips = 0;
        }
        if old.day != day {
            self.changed = true;
            old.day = day.into();
            old.tips = 0;
            if silence <= MIDNIGHT_GAP_SECS {
                old.tips = tips; // else there is no telling on which day it fell
            }
        } else {
            old.tips += tips;
        }
        self.changed |= tips > 0;
        old.count = count;
        old.seen = now;
        tips
    }

    /// Save if anything that matters changed, or if the last save is long ago.
    pub fn save_if_due(&mut self, now: f64) -> Result<(), String> {
        if self.changed || (now - self.saved_at).abs() > SAVE_SECS {
            self.save(now)
        } else {
            Ok(())
        }
    }

    pub fn save(&mut self, now: f64) -> Result<(), String> {
        self.changed = false;
        self.saved_at = now;
        let Some(path) = self.path.as_ref().filter(|_| !self.stations.is_empty()) else {
            return Ok(());
        };
        let fail = |e: std::io::Error| format!("cannot save {}: {e}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        // Replace the file in one step, so a power cut cannot leave half of it.
        let part = path.with_extension("part");
        std::fs::write(&part, format(&self.stations)).map_err(fail)?;
        std::fs::rename(&part, path).map_err(fail)
    }
}

fn format(stations: &BTreeMap<u8, Station>) -> String {
    let mut out = String::from("# davis-rtlsdr: station models and today's rain (0.01 in tips)\n");
    for (id, s) in stations {
        out += &format!("id={id} vue={}", u8::from(s.vue));
        if let Some(r) = &s.rain {
            out += &format!(" count={} day={} tips={} seen={:.0}", r.count, r.day, r.tips, r.seen);
        }
        out += "\n";
    }
    out
}

/// Reads what it can; damaged lines are skipped.
fn parse(text: &str) -> BTreeMap<u8, Station> {
    let mut stations = BTreeMap::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let map: BTreeMap<&str, &str> =
            line.split_whitespace().filter_map(|w| w.split_once('=')).collect();
        let Some(id) = map.get("id").and_then(|v| v.parse().ok()) else { continue };
        let rain = || {
            Some(Rain {
                count: map.get("count")?.parse().ok()?,
                day: map.get("day")?.to_string(),
                tips: map.get("tips")?.parse().ok()?,
                seen: map.get("seen")?.parse().ok()?,
            })
        };
        stations.insert(id, Station { vue: map.get("vue") == Some(&"1"), rain: rain() });
    }
    stations
}

#[cfg(test)]
mod tests {
    use super::*;

    const D1: &str = "2026-12-25";
    const D2: &str = "2026-12-26";

    #[test]
    fn counts_rain_over_the_rollover_and_midnight() {
        let mut s = State::default();
        assert_eq!(s.tips_on(1, D1), None);
        s.rain(1, 126, 1000.0, D1);
        assert_eq!(s.tips_on(1, D1), Some(0));
        assert_eq!(s.rain(1, 1, 1010.0, D1), 3);
        assert_eq!(s.tips_on(1, D1), Some(3));
        assert_eq!(s.tips_on(1, D2), Some(0), "a new day starts dry");
        s.rain(1, 3, 1020.0, D2);
        assert_eq!(s.tips_on(1, D2), Some(2));
    }

    #[test]
    fn rain_while_not_running_counts_for_the_same_day_only() {
        let mut s = State::default();
        s.rain(1, 10, 0.0, D1);
        s.rain(1, 60, 7200.0, D1);
        assert_eq!(s.tips_on(1, D1), Some(50));
        s.rain(1, 90, 40000.0, D2);
        assert_eq!(s.tips_on(1, D2), Some(0));
        s.rain(1, 91, 40010.0, D2);
        assert_eq!(s.tips_on(1, D2), Some(1));
    }

    #[test]
    fn a_counter_reset_is_not_rain() {
        let mut s = State::default();
        s.rain(1, 69, 0.0, D1);
        s.rain(1, 70, 10.0, D1);
        assert_eq!(s.rain(1, 0, 20.0, D1), 0);
        s.rain(1, 1, 30.0, D1);
        assert_eq!(s.tips_on(1, D1), Some(2));
    }

    #[test]
    fn survives_saving_and_loading() {
        let dir = std::env::temp_dir().join(format!("davis-rtlsdr-test-{}", std::process::id()));
        let path = dir.join("stations");
        let mut s = State::load(Some(path.clone())).unwrap();
        s.rain(1, 69, 100.0, D1);
        s.rain(1, 71, 110.0, D1);
        s.set_vue(1);
        s.set_vue(4);
        s.save_if_due(110.0).unwrap();
        let mut t = State::load(Some(path)).unwrap();
        assert_eq!(t.stations, s.stations);
        assert!(t.is_vue(4) && !t.is_vue(2));
        t.rain(1, 72, 200.0, D1);
        assert_eq!(t.tips_on(1, D1), Some(3));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn damaged_lines_are_skipped() {
        let s = parse("garbage\nid=x vue=1\nid=2 vue=1 count=5 day=\n\nid=3 vue=0\n");
        assert_eq!(s.keys().copied().collect::<Vec<_>>(), [2, 3]);
        assert!(s[&2].vue && s[&2].rain.is_none());
    }
}
