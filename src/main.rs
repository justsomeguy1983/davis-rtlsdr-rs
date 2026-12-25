//! Receive and decode Davis Vantage Pro2 / Vue ISS packets (US 902-928 MHz
//! frequency hopping) with an RTL-SDR dongle.
//!
//! RF: GFSK, 19.2 kbit/s, 51 channels, fixed pseudo-random hop sequence.
//! Timing: one packet every (41 + ID) / 16 s, counting IDs from 0.
//! Packet: preamble 0xAAAA, sync 0xCB89, 8 data bytes (LSB first on air), of
//! which the last 2 are a CRC-16/CCITT.

mod demod;
mod http;
mod protocol;
mod rtlsdr;
mod scan;
mod selftest;
mod state;
mod table;
mod tracker;

use demod::{median, Demod, Iq, FS};
use protocol::{decode, hex, round_to, Message, Value, US_CHANNELS};
use std::ffi::{c_char, c_int, c_long};
use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::PoisonError;
use tracker::{Heard, Timeout, Tracker};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const CHUNK: usize = 16384; // ~61 ms

const HELP: &str = "\
Receive Davis Vantage Pro2 / Vue ISS packets (US 902-928 MHz) with an RTL-SDR.

Usage: davis-rtlsdr [options]

  --id N          ISS transmitter ID 1-8 (default: the first station heard;
                  give the ID if a neighbor's station is in range too)
  --gain DB       tuner gain in dB (default: automatic)
  --ppm N         dongle frequency correction, ppm
  --fc HZ         extra fixed tuning offset, Hz
  --device N      RTL-SDR device index (default 0)
  --vue           the station is a Vantage Vue (else found out in a few minutes
                  and remembered); affects the wind direction
  --maxmissed N   packets missed in a row before searching again (default 12)
  -t, --table     show a table that updates in place
  --scan          list the stations in range and their IDs (2.6 minutes)
  --http PORT     serve the latest readings as JSON at http://HOST:PORT/current
                  (or --http ADDRESS:PORT to listen on one address only)
  --json          one JSON object per line
  -q, --quiet     only print decoded packets
  -v, --verbose   diagnostic output (default)
  --status SECS   seconds between status lines (default 5)
  --bursts        also log every individual RF burst
  --selftest      run the offline DSP/decoder test
  --replay FILE   decode a recording (cu8, 268800 S/s, one channel)
  -h, --help      show this help";

struct Args {
    /// Station to follow; None follows the first one heard.
    id: Option<u8>,
    gain: Option<f64>,
    ppm: i32,
    fc: i64,
    device: u32,
    vue: bool,
    max_missed: u32,
    json: bool,
    table: bool,
    scan: bool,
    http: Option<String>,
    verbose: bool,
    status: f64,
    bursts: bool,
    selftest: bool,
    replay: Option<String>,
    help: bool,
}

impl Args {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut a = Args {
            id: None,
            gain: None,
            ppm: 0,
            fc: 0,
            device: 0,
            vue: false,
            max_missed: 12,
            json: false,
            table: false,
            scan: false,
            http: None,
            verbose: true,
            status: 5.0,
            bursts: false,
            selftest: false,
            replay: None,
            help: false,
        };
        let mut args = args;
        while let Some(arg) = args.next() {
            // accept both "--id 2" and "--id=2"
            let (name, mut inline) = match arg.split_once('=') {
                Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
                _ => (arg, None),
            };
            let mut value = || {
                inline.take().or_else(|| args.next()).ok_or(format!("{name} needs a value"))
            };
            match name.as_str() {
                "--id" => a.id = Some(number(&name, &value()?)?),
                "--gain" => a.gain = Some(number(&name, &value()?)?),
                "--ppm" => a.ppm = number(&name, &value()?)?,
                "--fc" => a.fc = number(&name, &value()?)?,
                "--device" => a.device = number(&name, &value()?)?,
                "--maxmissed" => a.max_missed = number(&name, &value()?)?,
                "--status" => a.status = number(&name, &value()?)?,
                "--http" => a.http = Some(http::address(&value()?)),
                "--replay" => a.replay = Some(value()?),
                "--vue" => a.vue = true,
                "--json" => a.json = true,
                "--scan" => a.scan = true,
                "-t" | "--table" => a.table = true,
                "-v" | "--verbose" => a.verbose = true,
                "-q" | "--quiet" => a.verbose = false,
                "--bursts" => a.bursts = true,
                "--selftest" => a.selftest = true,
                "-h" | "--help" => a.help = true,
                _ => return Err(format!("unknown option {name}")),
            }
            if let Some(v) = inline {
                return Err(format!("{name} takes no value (got {v})"));
            }
        }
        if a.id.is_some_and(|id| !(1..=8).contains(&id)) {
            return Err("--id must be 1-8".into());
        }
        if a.scan && (a.table || a.json || a.replay.is_some()) {
            return Err("--scan cannot be combined with --table, --json or --replay".into());
        }
        if a.http.is_some() && (a.scan || a.replay.is_some()) {
            return Err("--http cannot be combined with --scan or --replay".into());
        }
        if a.table {
            if a.json || a.replay.is_some() {
                return Err("--table cannot be combined with --json or --replay".into());
            }
            a.verbose = false; // log lines would break up the table
        }
        Ok(a)
    }
}

fn number<T: std::str::FromStr>(name: &str, text: &str) -> Result<T, String> {
    text.parse().map_err(|_| format!("{name}: not a valid value: {text}"))
}

fn log(text: impl std::fmt::Display) {
    eprintln!("# {text}");
}

fn db(x: f32) -> f64 {
    10.0 * (f64::from(x) + 1e-12).log10()
}

fn unix_time() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

// ---------------------------------------------------------------- C library
#[repr(C)]
struct Tm {
    sec: c_int,
    min: c_int,
    hour: c_int,
    mday: c_int,
    mon: c_int,
    year: c_int,
    wday: c_int,
    yday: c_int,
    isdst: c_int,
    gmtoff: c_long,
    zone: *const c_char,
}

extern "C" {
    fn signal(signum: c_int, handler: extern "C" fn(c_int)) -> usize;
    fn localtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
    fn gmtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: c_int) {
    STOP.store(true, Ordering::Relaxed);
}

type BreakDown = unsafe extern "C" fn(*const i64, *mut Tm) -> *mut Tm;

/// Date and time of day, in local time or UTC depending on `convert`.
fn date_time(unix: f64, convert: BreakDown) -> Option<(String, String)> {
    let secs = unix as i64;
    // SAFETY: Tm matches glibc's 64-bit `struct tm`, for which all-zero is valid;
    // both pointers are valid for the call.
    let tm = unsafe {
        let mut tm: Tm = std::mem::zeroed();
        if convert(&secs, &mut tm).is_null() {
            return None;
        }
        tm
    };
    Some((
        format!("{:04}-{:02}-{:02}", tm.year + 1900, tm.mon + 1, tm.mday),
        format!("{:02}:{:02}:{:02}", tm.hour, tm.min, tm.sec),
    ))
}

fn local_clock(unix: f64) -> String {
    date_time(unix, localtime_r).map_or("??:??:??".into(), |(_, time)| time)
}

fn local_day(unix: f64) -> String {
    date_time(unix, localtime_r).map_or(String::new(), |(day, _)| day)
}

fn utc_stamp(unix: f64) -> Option<String> {
    date_time(unix, gmtime_r).map(|(day, time)| format!("{day}T{time}Z"))
}

// ---------------------------------------------------------------- output
/// How a packet was received, printed next to its contents.
struct Reception {
    time: f64,
    channel: Option<usize>,
    freq_err_hz: f64,
    afc_hz: f64,
}

/// Print one packet. Fails when the reader of our output has gone away.
fn emit(msg: &Message, rx: &Reception, args: &Args) -> Result<(), String> {
    let (ferr, afc) = (rx.freq_err_hz.round_ties_even() as i64, rx.afc_hz.round_ties_even() as i64);
    let line = if args.json {
        let mut s = format!(
            "{{\"id\": {}, \"type\": {}, \"battery_low\": {}, \"raw\": \"{}\"",
            msg.id, msg.kind, msg.battery_low, hex(&msg.raw)
        );
        for (k, v) in &msg.fields {
            s += &format!(", \"{k}\": {v}");
        }
        s += &format!(", \"time\": {:?}", round_to(rx.time, 3));
        if let Some(ch) = rx.channel {
            s += &format!(", \"channel\": {ch}");
        }
        s + &format!(", \"freq_err_hz\": {ferr}, \"afc_hz\": {afc}}}")
    } else {
        let clock = match rx.channel {
            Some(_) => local_clock(rx.time),
            None => format!("{:.3}s", rx.time), // position in a recording
        };
        let mut s = format!("{clock} ID{} {} battery_low={}", msg.id, hex(&msg.raw), msg.battery_low);
        for (k, v) in &msg.fields {
            s += &format!(" {k}={v}");
        }
        if args.verbose {
            let ch = rx.channel.map_or(String::new(), |c| format!("ch={c} "));
            s += &format!("  [{ch}ferr={ferr:+}Hz afc={afc:+}Hz]");
        }
        s
    };
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").and_then(|()| out.flush()).map_err(|e| format!("cannot write output: {e}"))
}

/// Rain from bucket tips of 0.01 in.
fn inches(tips: i64) -> Value {
    Value::Float(round_to(tips as f64 * 0.01, 2))
}

/// Adds the rainfall since the previous rain packet.
#[derive(Default)]
struct RainMeter {
    last: Option<i64>,
}

impl RainMeter {
    fn update(&mut self, msg: &mut Message) {
        if let Some(count) = msg.rain_count() {
            if let Some(last) = self.last {
                let tips = (count - last).rem_euclid(128);
                msg.fields.push(("rain_in", inches(tips)));
            }
            self.last = Some(count);
        }
    }
}

// ---------------------------------------------------------------- receiver
/// Signal statistics since the last status line.
#[derive(Default)]
struct Stats {
    floors_db: Vec<f32>,
    peak: f32,
    clipped: usize,
    samples: usize,
    bursts: u32,
    best_db: f64,
}

impl Stats {
    /// Returns the burst strength over noise in dB, if the chunk holds a burst.
    fn add(&mut self, iq: &[Iq]) -> Option<f64> {
        const BLOCK: usize = 56; // ~3-symbol blocks
        let blocks: Vec<f32> = iq
            .chunks_exact(BLOCK)
            .map(|b| b.iter().map(|s| s.power()).sum::<f32>() / BLOCK as f32)
            .collect();
        let floor = db(median(&blocks));
        self.floors_db.push(floor as f32);
        self.peak = iq.iter().map(|s| s.power()).fold(self.peak, f32::max);
        self.clipped += iq.iter().filter(|s| s.re.abs() > 0.98 || s.im.abs() > 0.98).count();
        self.samples += iq.len();
        let snr = db(blocks.iter().copied().fold(0.0, f32::max)) - floor;
        if snr <= 10.0 {
            return None;
        }
        self.bursts += 1;
        self.best_db = self.best_db.max(snr);
        Some(snr)
    }
}

fn channel_mhz(channel: usize, args: &Args) -> f64 {
    (f64::from(US_CHANNELS[channel]) + args.fc as f64) / 1e6
}

fn tune(sdr: &mut rtlsdr::Device, channel: usize, args: &Args, why: &str) -> Result<(), String> {
    let hz = i64::from(US_CHANNELS[channel]) + args.fc;
    sdr.tune(u32::try_from(hz).map_err(|_| "--fc is out of range")?)?;
    if args.verbose && !why.is_empty() {
        log(format!("tune -> ch {channel:2}  {:.4} MHz  ({why})", channel_mhz(channel, args)));
    }
    Ok(())
}

/// Open the dongle and set everything but the frequency.
fn open_radio(args: &Args) -> Result<rtlsdr::Device, String> {
    log(format!("Opening RTL-SDR device #{} ...", args.device));
    let mut sdr = rtlsdr::Device::open(args.device).map_err(|e| {
        format!("{e}\n  Is another program using the dongle? Is your user in the plugdev group?")
    })?;
    let rate = sdr.set_sample_rate(FS as u32)?;
    if args.ppm != 0 {
        sdr.set_ppm(args.ppm)?;
    }
    if args.verbose {
        let gains: Vec<String> =
            sdr.gains().iter().map(|&g| (f64::from(g) / 10.0).to_string()).collect();
        log(format!("Tuner gains available (dB): {}", gains.join(", ")));
    }
    let gain = sdr.set_gain(args.gain)?.map_or("auto".to_string(), |g| format!("{g} dB"));
    log(format!(
        "Sample rate {rate} S/s, gain {gain}, ppm {}, tuning offset {} Hz",
        args.ppm, args.fc
    ));
    Ok(sdr)
}

/// Listen on one channel for a full hop cycle and list the stations heard.
fn run_scan(args: &Args) -> Result<(), String> {
    let mut sdr = open_radio(args)?;
    tune(&mut sdr, 0, args, "")?;
    sdr.reset_buffer()?;
    log(format!(
        "Scanning for Davis stations, about {:.1} minutes. Ctrl+C stops early.",
        scan::SCAN_SECS / 60.0
    ));
    let live = std::io::stderr().is_terminal(); // show a countdown
    let start = Instant::now();
    let mut scan = scan::Scan::new(args.vue, state::State::load(state::default_path())?);
    let mut iq = Vec::with_capacity(CHUNK);
    let mut shown = u64::MAX;
    while !STOP.load(Ordering::Relaxed) {
        let left = scan::SCAN_SECS - start.elapsed().as_secs_f64();
        if left <= 0.0 {
            break;
        }
        if live && left as u64 != shown {
            shown = left as u64;
            eprint!("\r# {shown} s left \x1b[K");
        }
        sdr.read(&mut iq, CHUNK)?;
        for id in scan.feed(&iq) {
            if live {
                eprint!("\r\x1b[K");
            }
            log(format!("Heard station ID {id}"));
        }
    }
    if live {
        eprint!("\r\x1b[K");
    }
    drop(sdr); // librtlsdr prints a line on closing; keep it above the report
    let text: String = scan.report().iter().map(|l| format!("{l}\n")).collect();
    std::io::stdout().write_all(text.as_bytes()).map_err(|e| format!("cannot write output: {e}"))
}

fn run(args: &Args) -> Result<(), String> {
    if args.table && !std::io::stdout().is_terminal() {
        return Err("--table needs a terminal; use --json to write to a file or pipe".into());
    }
    let mut state = state::State::load(state::default_path())?;
    let mut save_failed = false;
    let web = http::Shared::default();
    if let Some(address) = &args.http {
        let bound = http::serve(address, web.clone())?;
        log(format!("Serving the latest readings at http://{bound}/current"));
    }

    let mut sdr = open_radio(args)?;
    let mut tracker = Tracker::new(args.id, args.max_missed, FS as f64);
    tune(&mut sdr, tracker.channel(), args, "")?;
    sdr.reset_buffer()?;
    log(format!(
        "Listening for {} on ch {} {:.4} MHz (the first packet can take up to {:.0} s \
         while the station hops to this channel)",
        args.id.map_or("any station".into(), |id| format!("ID {id}")),
        tracker.channel(),
        channel_mhz(tracker.channel(), args),
        tracker.cycle()
    ));

    let start = Instant::now(); // monotonic, so clock changes cannot break tracking
    let now = || start.elapsed().as_secs_f64();
    let mut demod = Demod::new();
    let mut iq = Vec::with_capacity(CHUNK);
    let mut stats = Stats::default();
    let mut rain_started = false; // got a rain count from this station in this run
    let mut shown_id = None; // whose readings we have been collecting
    let (mut n_ours, mut n_other) = (0u64, 0u64);
    let mut last_ok: Option<f64> = None;
    let mut warned = false;
    let mut last_status = 0.0;
    let mut screen = match args.table {
        true => Some(table::Screen::open(local_clock(unix_time()))?),
        false => None,
    };

    while !STOP.load(Ordering::Relaxed) {
        sdr.read(&mut iq, CHUNK)?;
        let (t_end, wall_end) = (now(), unix_time());
        if args.verbose {
            if let Some(snr) = stats.add(&iq) {
                if args.bursts {
                    log(format!("  burst on ch {}: +{snr:.0} dB over noise", tracker.channel()));
                }
            }
        }

        let afc_before = demod.afc_hz;
        for pkt in demod.process(&iq) {
            let age = (demod.n - pkt.abs_idx) as f64 / FS as f64;
            let sender = (pkt.data[0] & 7) + 1;
            let mut msg = decode(&pkt.data, args.vue || state.is_vue(sender));
            let channel = tracker.channel(); // where it was received
            let heard = tracker.packet(msg.id, t_end - age, pkt.offset_hz);
            if let Heard::OffSchedule(secs) = heard {
                demod.afc_hz = afc_before;
                if args.verbose {
                    log(format!("  (ignored a packet {secs:+.1} s off schedule)"));
                }
                continue;
            }
            let ours = heard != Heard::OtherStation;
            if ours {
                if shown_id != Some(msg.id) {
                    // never mix the readings of two stations
                    shown_id = Some(msg.id);
                    rain_started = false;
                    *web.lock().unwrap_or_else(PoisonError::into_inner) = http::Latest::default();
                    if let Some(s) = &mut screen {
                        s.follow(msg.id);
                    }
                }
                // Only trust packets that came on schedule with this: it is for good.
                if heard == Heard::Expected && msg.is_vue_only() && !state.is_vue(msg.id) {
                    state.set_vue(msg.id);
                    msg = decode(&pkt.data, true);
                    if screen.is_none() {
                        log(format!("Station {} is a Vantage Vue; remembering that", msg.id));
                    }
                }
                let time = wall_end - age;
                let day = local_day(time);
                if let Some(count) = msg.rain_count() {
                    let tips = state.rain(msg.id, count, time, &day);
                    if rain_started {
                        msg.fields.push(("rain_in", inches(tips)));
                    }
                    rain_started = true;
                    if let Some(today) = state.tips_on(msg.id, &day) {
                        msg.fields.push(("rain_today_in", inches(today)));
                    }
                }
                let mut latest = web.lock().unwrap_or_else(PoisonError::into_inner);
                latest.id = Some(msg.id);
                latest.vue = args.vue || state.is_vue(msg.id);
                latest.battery_ok = Some(!msg.battery_low);
                latest.last_packet = utc_stamp(time);
                latest.rain_today_in = state.tips_on(msg.id, &day).map(|t| inches(t).as_f64());
                latest.readings.extend(msg.fields.iter().cloned());
            }
            let rx = Reception {
                time: wall_end - age,
                channel: Some(channel),
                freq_err_hz: pkt.freq_err_hz,
                afc_hz: demod.afc_hz,
            };
            match &mut screen {
                Some(s) if ours => s.packet(&msg, t_end - age, &local_clock(rx.time)),
                Some(_) => {}
                None => emit(&msg, &rx, args)?,
            }
            if !ours {
                n_other += 1;
                // its frequency offset must not throw off reception of our station
                if tracker.is_following() {
                    demod.afc_hz = afc_before;
                } else {
                    demod.unlock();
                }
                if args.verbose {
                    log(format!("  (packet from ID {}, not the station we follow)", msg.id));
                }
                continue;
            }
            n_ours += 1;
            last_ok = Some(t_end - age);
            if let Heard::Found { leaked_from, error_hz } = heard {
                if let Some(from) = leaked_from {
                    demod.afc_hz = error_hz;
                    if screen.is_none() {
                        log(format!("Packet leaked from ch {from} into ch {channel}"));
                    }
                }
                if screen.is_none() {
                    log(format!("*** Got ID {} - now following the hop sequence", msg.id));
                }
            }
            tune(&mut sdr, tracker.channel(), args, "next hop")?;
        }

        if let Some(timeout) = tracker.tick(now()) {
            let why = match timeout {
                Timeout::Missed => {
                    if let Some(s) = screen.as_mut().filter(|_| tracker.is_confirmed()) {
                        s.missed();
                    }
                    format!("MISSED packet, {} in a row", tracker.misses())
                }
                Timeout::WrongLock => "that lock was wrong, searching again".into(),
                Timeout::Lost => "lost the station, searching again".into(),
                Timeout::NextChannel => "nothing heard, searching on another channel".into(),
            };
            if timeout != Timeout::Missed {
                demod.unlock();
                if screen.is_none() && !args.verbose {
                    log(&why);
                }
            }
            tune(&mut sdr, tracker.channel(), args, &why)?;
        }

        web.lock().unwrap_or_else(PoisonError::into_inner).receiving =
            tracker.is_following() && tracker.misses() < 3;
        if let Err(e) = state.save_if_due(wall_end) {
            if !save_failed && screen.is_none() {
                log(format!("{e} (rain totals will not survive a restart)"));
            }
            save_failed = true;
        }

        let t = now();
        if let Some(s) = &mut screen {
            let status = table::Status {
                tracking: tracker.is_following(),
                misses: tracker.misses(),
                channel: tracker.channel(),
                mhz: channel_mhz(tracker.channel(), args),
            };
            s.refresh(&status, t, &local_clock(unix_time()))?;
        }
        if args.verbose && t - last_status >= args.status {
            last_status = t;
            let st = std::mem::take(&mut stats);
            let diag = std::mem::take(&mut demod.diag);
            let mut line = format!(
                "[{}] ch {:2} {:.4} MHz | noise {:6.1} dBFS peak {:6.1} | bursts {}",
                if tracker.is_following() { "TRACKING" } else { "HUNTING " },
                tracker.channel(), channel_mhz(tracker.channel(), args),
                median(&st.floors_db), db(st.peak), st.bursts
            );
            if st.bursts > 0 {
                line += &format!(" (best +{:.0} dB)", st.best_db);
            }
            line += &format!(
                " | sync {} crc-fail {} | afc {:+.0} Hz | pkts {}:{n_ours} other:{n_other}",
                diag.n_sync, diag.n_crc_fail, demod.afc_hz,
                tracker.id().map_or("any ID".into(), |id| format!("ID{id}"))
            );
            let clip = 100.0 * st.clipped as f64 / st.samples.max(1) as f64;
            if clip > 0.1 {
                line += &format!(" | CLIPPING {clip:.1}% -> lower --gain");
            }
            line += &match last_ok {
                Some(ok) => format!(" | last pkt {:.0}s ago", t - ok),
                None => format!(" | {t:.0}s since start"),
            };
            log(line);
            if !diag.bad.is_empty() {
                let bad: Vec<String> = diag.bad.iter().map(|b| hex(b)).collect();
                log(format!("    CRC-failed frames (sync seen, data corrupt): {}", bad.join(" ")));
            }
            if !diag.coarse.is_empty() {
                let jumps: Vec<String> = diag.coarse.iter().map(|c| format!("{c:+.0}")).collect();
                log(format!("    coarse AFC jumps: {} Hz", jumps.join(", ")));
            }
            if last_ok.is_none() && !warned && t > tracker.cycle() + 10.0 {
                warned = true;
                log("    No packet after a full hop cycle. Check: --id matches the ISS DIP \
                     switches/console channel, antenna attached, try --gain 30..49.6, and that \
                     the station is US 915 MHz.");
            }
        }
    }
    state.save(unix_time())
}

fn replay(path: &str, args: &Args) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{path}: {e}");
    let mut file = std::fs::File::open(path).map_err(fail)?;
    let mut demod = Demod::new();
    let mut rain = RainMeter::default();
    loop {
        let mut bytes = Vec::with_capacity(CHUNK * 2);
        (&mut file).take(CHUNK as u64 * 2).read_to_end(&mut bytes).map_err(fail)?;
        if bytes.is_empty() || STOP.load(Ordering::Relaxed) {
            return Ok(());
        }
        let iq: Vec<Iq> = bytes.chunks_exact(2).map(|b| Iq::from_u8(b[0], b[1])).collect();
        for pkt in demod.process(&iq) {
            let mut msg = decode(&pkt.data, args.vue);
            rain.update(&mut msg);
            let rx = Reception {
                time: pkt.abs_idx as f64 / FS as f64,
                channel: None,
                freq_err_hz: pkt.freq_err_hz,
                afc_hz: demod.afc_hz,
            };
            emit(&msg, &rx, args)?;
        }
    }
}

fn main() -> ExitCode {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("davis-rtlsdr: {e}\nTry --help.");
            return ExitCode::from(2);
        }
    };
    if args.help {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.selftest {
        return if selftest::run() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    // SAFETY: the handler only stores to an atomic. 2 = SIGINT, 15 = SIGTERM.
    unsafe {
        signal(2, on_signal);
        signal(15, on_signal);
    }
    let result = match &args.replay {
        Some(path) => replay(path, &args),
        None if args.scan => run_scan(&args),
        None => run(&args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("davis-rtlsdr: {e}");
            ExitCode::FAILURE
        }
    }
}
