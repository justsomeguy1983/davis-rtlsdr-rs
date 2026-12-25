//! Minimal safe wrapper around the parts of librtlsdr this program uses.

use crate::demod::Iq;
use std::ffi::{c_int, c_void};
use std::ptr;

#[repr(C)]
struct RawDev {
    _private: [u8; 0],
}

#[link(name = "rtlsdr")]
extern "C" {
    fn rtlsdr_get_device_count() -> u32;
    fn rtlsdr_open(dev: *mut *mut RawDev, index: u32) -> c_int;
    fn rtlsdr_close(dev: *mut RawDev) -> c_int;
    fn rtlsdr_set_center_freq(dev: *mut RawDev, freq: u32) -> c_int;
    fn rtlsdr_set_freq_correction(dev: *mut RawDev, ppm: c_int) -> c_int;
    fn rtlsdr_get_tuner_gains(dev: *mut RawDev, gains: *mut c_int) -> c_int;
    fn rtlsdr_set_tuner_gain(dev: *mut RawDev, gain: c_int) -> c_int;
    fn rtlsdr_set_tuner_gain_mode(dev: *mut RawDev, manual: c_int) -> c_int;
    fn rtlsdr_set_sample_rate(dev: *mut RawDev, rate: u32) -> c_int;
    fn rtlsdr_get_sample_rate(dev: *mut RawDev) -> u32;
    fn rtlsdr_reset_buffer(dev: *mut RawDev) -> c_int;
    fn rtlsdr_read_sync(dev: *mut RawDev, buf: *mut c_void, len: c_int, n_read: *mut c_int) -> c_int;
}

/// An open dongle; closed when dropped. The pointer is valid for its lifetime.
pub struct Device {
    dev: *mut RawDev,
    bytes: Vec<u8>,
}

fn check(what: &str, code: c_int) -> Result<(), String> {
    if code < 0 { Err(format!("{what} failed (librtlsdr error {code})")) } else { Ok(()) }
}

impl Device {
    pub fn open(index: u32) -> Result<Self, String> {
        // SAFETY: takes no arguments and has no preconditions.
        let count = unsafe { rtlsdr_get_device_count() };
        if index >= count {
            return Err(format!("no RTL-SDR device #{index} ({count} found)"));
        }
        let mut dev = ptr::null_mut();
        // SAFETY: `dev` is a valid place for the handle.
        check("open", unsafe { rtlsdr_open(&mut dev, index) })?;
        if dev.is_null() {
            return Err("open returned no device".into());
        }
        Ok(Device { dev, bytes: Vec::new() })
    }

    pub fn set_sample_rate(&mut self, rate: u32) -> Result<u32, String> {
        // SAFETY: `self.dev` is open.
        unsafe {
            check("set sample rate", rtlsdr_set_sample_rate(self.dev, rate))?;
            Ok(rtlsdr_get_sample_rate(self.dev))
        }
    }

    pub fn set_ppm(&mut self, ppm: i32) -> Result<(), String> {
        // SAFETY: `self.dev` is open.
        check("set ppm", unsafe { rtlsdr_set_freq_correction(self.dev, ppm) })
    }

    /// Gains the tuner supports, in tenths of a dB.
    pub fn gains(&mut self) -> Vec<c_int> {
        // SAFETY: a null buffer asks for the count; then the buffer has that size.
        unsafe {
            let n = rtlsdr_get_tuner_gains(self.dev, ptr::null_mut()).max(0);
            let mut gains = vec![0; n as usize];
            if n > 0 {
                rtlsdr_get_tuner_gains(self.dev, gains.as_mut_ptr());
            }
            gains
        }
    }

    /// Set the supported gain nearest to `db`, or automatic gain for `None`.
    /// Returns the gain chosen.
    pub fn set_gain(&mut self, db: Option<f64>) -> Result<Option<f64>, String> {
        let chosen = match db {
            None => None,
            Some(db) => {
                let distance = |g: &c_int| (f64::from(*g) - db * 10.0).abs();
                let nearest =
                    self.gains().into_iter().min_by(|a, b| distance(a).total_cmp(&distance(b)));
                Some(nearest.ok_or("the tuner reports no gain settings")?)
            }
        };
        // SAFETY: `self.dev` is open.
        unsafe {
            check("set gain mode", rtlsdr_set_tuner_gain_mode(self.dev, c_int::from(chosen.is_some())))?;
            if let Some(g) = chosen {
                check("set gain", rtlsdr_set_tuner_gain(self.dev, g))?;
            }
        }
        Ok(chosen.map(|g| f64::from(g) / 10.0))
    }

    pub fn tune(&mut self, hz: u32) -> Result<(), String> {
        // SAFETY: `self.dev` is open.
        check("tune", unsafe { rtlsdr_set_center_freq(self.dev, hz) })
    }

    pub fn reset_buffer(&mut self) -> Result<(), String> {
        // SAFETY: `self.dev` is open.
        check("reset buffer", unsafe { rtlsdr_reset_buffer(self.dev) })
    }

    /// Block until `out` is filled (the byte count must be a multiple of 512).
    pub fn read(&mut self, out: &mut Vec<Iq>, samples: usize) -> Result<(), String> {
        self.bytes.resize(samples * 2, 0);
        let len = c_int::try_from(self.bytes.len()).map_err(|_| "read too large")?;
        let mut n_read = 0;
        // SAFETY: the buffer is `len` bytes long and outlives the call.
        let code = unsafe {
            rtlsdr_read_sync(self.dev, self.bytes.as_mut_ptr().cast(), len, &mut n_read)
        };
        check("read", code)?;
        if n_read != len {
            return Err(format!("short read ({n_read} of {len} bytes) - samples lost"));
        }
        out.clear();
        out.extend(self.bytes.chunks_exact(2).map(|b| Iq::from_u8(b[0], b[1])));
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: `self.dev` is open and is not used after this.
        unsafe { rtlsdr_close(self.dev) };
    }
}
