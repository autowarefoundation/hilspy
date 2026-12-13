//! Cepton STDV point packets: the layout the Cepton SDK2 and SDK3 read
//! (`cepton_sdk2` `parse_stdv`, `cepton_sdk3` `parse_std_v`).
//!
//! A 24-byte header (`STDV`, u8 version, u8 header size, i64 microseconds
//! since the Unix epoch at 8, u8 point size at 17, u16 point count at 18,
//! u32 sequence at 20), then 10-byte points: int16 x (right), u16 y
//! (forward), int16 z (up) in units of 5 mm, u8 reflectivity, u8
//! microseconds since the previous point, u8 channel, u8 flags.

use super::packet::{i16_at, u16_at, u32_at, Cloud, Decoded, Encoder, Frame, Points};
use super::proto::{CeptonLayout, Profile};
use super::Model;
use crate::error::{Error, Result};
use crate::message::{now_timestamp, Packet};

const MAGIC: &[u8; 4] = b"STDV";
const HEADER: usize = 24;
const POINT: usize = 10;
/// Metres per coordinate unit.
const UNIT: f64 = 0.005;

const SECOND_RETURN: u8 = 0x10;
const NO_RETURN: u8 = 0x20;
const PARITY: u8 = 0x04;

/// A validated [`CeptonLayout`].
#[derive(Debug)]
pub(crate) struct Cepton {
    pub(crate) channels: usize,
    points_per_packet: usize,
}

impl Cepton {
    pub(crate) fn new(p: &'static Profile, l: &CeptonLayout) -> Result<Self> {
        let bad = |what: String| Error::Config(format!("LiDAR profile {:?}: {what}", p.name));
        let ppp = l.points_per_packet as usize;
        if ppp == 0 || HEADER + ppp * POINT > 65507 {
            return Err(bad(format!(
                "{ppp} points per packet do not fit a datagram"
            )));
        }
        if l.channels == 0 || l.channels > 256 {
            return Err(bad("a Cepton sensor has 1 to 256 channels".into()));
        }
        if p.return_modes.iter().any(|m| m.returns.len() > 2) {
            return Err(bad("Cepton points carry one or two returns".into()));
        }
        if !(p.azimuth_start < p.azimuth_end && p.azimuth_start > -90.0 && p.azimuth_end < 90.0) {
            return Err(bad(
                "needs -90 < azimuth_start < azimuth_end < 90 (y is forward)".into(),
            ));
        }
        Ok(Self {
            channels: l.channels as usize,
            points_per_packet: ppp,
        })
    }

    pub(crate) fn max_packet_size(&self) -> usize {
        HEADER + self.points_per_packet * POINT
    }

    pub(crate) fn decode(
        &self,
        model: &Model,
        data: &[u8],
        received: Option<f64>,
    ) -> Result<Decoded> {
        let name = model.name();
        let return_mode = &model.profile.return_modes[0];
        if data.len() < HEADER || &data[0..4] != MAGIC {
            // Sensor information and other packets of the port: four
            // ASCII letters, as STDV.
            if data.len() >= 4 && data[0..4].iter().all(u8::is_ascii_uppercase) {
                let received = (received.unwrap_or_else(now_timestamp) * 1e9).round() as i64;
                return Ok(Decoded {
                    timestamp: received,
                    return_mode,
                    rpm: None,
                    sequence: None,
                    cloud: Cloud::default(),
                    groups: Vec::new(),
                    frame: Frame::None,
                });
            }
            return Err(Error::decode(format!(
                "a {}-byte packet is not a {name} STDV packet",
                data.len()
            )));
        }
        let header = usize::from(data[5]);
        let point = usize::from(data[17]);
        let count = usize::from(u16_at(data, 18));
        if data[4] == 3 {
            return Err(Error::decode(format!(
                "{name}: STDV version 3 (the Ultra formats) is not supported"
            )));
        }
        if header < HEADER || point != POINT || data.len() < header + count * POINT {
            return Err(Error::decode(format!(
                "{name}: an STDV header of {header} bytes, {count} points of {point} bytes \
                 do not fit {} bytes",
                data.len()
            )));
        }
        let start = i64::from_le_bytes(data[8..16].try_into().unwrap()) * 1000;
        let sequence = u32_at(data, 20);
        let (min, max) = (model.profile.min_range, model.profile.max_range);
        let mut cloud = Cloud::default();
        let mut runs: Vec<(usize, bool)> = Vec::new();
        let mut t = start;
        for i in 0..count {
            let p = &data[header + i * POINT..header + (i + 1) * POINT];
            t += i64::from(p[7]) * 1000;
            let flags = p[9];
            let parity = flags & PARITY != 0;
            if runs.last().is_none_or(|r| r.1 != parity) {
                runs.push((cloud.len(), parity));
            }
            if flags & NO_RETURN != 0 {
                continue;
            }
            let xc = f64::from(i16_at(p, 0)) * UNIT;
            let yc = f64::from(u16_at(p, 2)) * UNIT;
            let zc = f64::from(i16_at(p, 4)) * UNIT;
            let d = (xc * xc + yc * yc + zc * zc).sqrt();
            if d < min || d > max {
                continue;
            }
            cloud.x.push(yc as f32);
            cloud.y.push(-xc as f32);
            cloud.z.push(zc as f32);
            cloud.intensity.push(p[6]);
            cloud.channel.push(p[8].into());
            cloud
                .azimuth
                .push(xc.atan2(yc).to_degrees().rem_euclid(360.0) as f32);
            cloud.distance.push(d as f32);
            cloud.ret.push(u8::from(flags & SECOND_RETURN != 0));
            cloud.time.push(t);
        }
        // A run that holds no kept point still marks where parity changed.
        let modes = &model.profile.return_modes;
        let return_mode = if cloud.ret.contains(&1) {
            modes
                .iter()
                .find(|m| m.returns.len() == 2)
                .unwrap_or(return_mode)
        } else {
            return_mode
        };
        Ok(Decoded {
            timestamp: start,
            return_mode,
            rpm: None,
            sequence: Some(sequence),
            cloud,
            groups: vec![(0, f64::NAN, start)],
            frame: Frame::Parity(runs),
        })
    }

    pub(crate) fn encode(
        &self,
        model: &Model,
        enc: &mut Encoder,
        points: &Points,
        intensity: Option<&[f64]>,
        timestamp: f64,
    ) -> Result<Vec<Packet>> {
        let name = model.name();
        let Points::Cartesian { x, y, z } = points else {
            return Err(Error::encode(format!(
                "{name} does not rotate: encoding takes x, y and z"
            )));
        };
        let p = model.profile;
        let (min, max) = (p.min_range, p.max_range);
        let (el0, el1) = (p.elevation_start, p.elevation_end);
        let fits = |v: f64, lo: f64, hi: f64| (lo..=hi).contains(&v);
        // (azimuth, x, y, z raw, reflectivity, channel, flags)
        let mut kept: Vec<(f64, i16, u16, i16, u8, u8, u8)> = Vec::with_capacity(x.len());
        for i in 0..x.len() {
            let (px, py, pz) = (x[i], y[i], z[i]);
            let d = (px * px + py * py + pz * pz).sqrt();
            if !(d >= min && d <= max) {
                continue;
            }
            let az = (-py).atan2(px).to_degrees();
            let el = (pz / d).asin().to_degrees();
            if !fits(az, p.azimuth_start, p.azimuth_end) || !fits(el, el0, el1) {
                continue;
            }
            let (xr, yr, zr) = (
                (-py / UNIT).round(),
                (px / UNIT).round(),
                (pz / UNIT).round(),
            );
            if !fits(xr, -32768.0, 32767.0)
                || !fits(yr, 0.0, 65535.0)
                || !fits(zr, -32768.0, 32767.0)
            {
                continue;
            }
            let band = ((el1 - el) / (el1 - el0) * self.channels as f64) as usize;
            let refl = intensity.map_or(0, |v| {
                v[if v.len() == 1 { 0 } else { i }]
                    .round()
                    .clamp(0.0, 255.0) as u8
            });
            kept.push((
                az,
                xr as i16,
                yr as u16,
                zr as i16,
                refl,
                band.min(self.channels - 1) as u8,
                0,
            ));
        }
        // Left to right; the first half of a frame has parity 0, the rest 1.
        kept.sort_by(|a, b| a.0.total_cmp(&b.0));
        // A frame needs both parities to end: pad a frame of under two
        // points with no-return records.
        while kept.len() < 2 {
            kept.push((0.0, 0, 0, 0, 0, 0, NO_RETURN));
        }
        let n = kept.len();
        let period = 60.0 / enc.rpm;
        let time_us = |i: usize| ((timestamp + period * i as f64 / n as f64) * 1e6).round() as i64;
        let mut packets = Vec::new();
        let mut i = 0;
        while i < n {
            // A packet ends when full or when the next point is more than a
            // time delta (one byte of microseconds) after the last.
            let t0 = time_us(i);
            let mut times = vec![t0];
            while times.len() < self.points_per_packet
                && i + times.len() < n
                && time_us(i + times.len()) - times[times.len() - 1] <= 255
            {
                times.push(time_us(i + times.len()));
            }
            let mut d = vec![0u8; HEADER + times.len() * POINT];
            d[0..4].copy_from_slice(MAGIC);
            d[5] = HEADER as u8;
            d[8..16].copy_from_slice(&t0.to_le_bytes());
            d[17] = POINT as u8;
            d[18..20].copy_from_slice(&(times.len() as u16).to_le_bytes());
            d[20..24].copy_from_slice(&enc.sequence.to_le_bytes());
            enc.sequence = enc.sequence.wrapping_add(1);
            for (j, k) in kept[i..i + times.len()].iter().enumerate() {
                let rel = if j == 0 { 0 } else { times[j] - times[j - 1] };
                let o = HEADER + j * POINT;
                d[o..o + 2].copy_from_slice(&k.1.to_le_bytes());
                d[o + 2..o + 4].copy_from_slice(&k.2.to_le_bytes());
                d[o + 4..o + 6].copy_from_slice(&k.3.to_le_bytes());
                d[o + 6] = k.4;
                d[o + 7] = rel as u8;
                d[o + 8] = k.5;
                d[o + 9] = k.6 | if 2 * (i + j) >= n { PARITY } else { 0 };
            }
            i += times.len();
            packets.push(Packet {
                data: d,
                timestamp: Some(t0 as f64 * 1e-6),
                ..Packet::default()
            });
        }
        Ok(packets)
    }
}
