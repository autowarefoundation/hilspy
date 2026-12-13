//! Seyond (Innovusion) InnoDataPackets: the layout of the Seyond LiDAR SDK
//! (`inno_lidar_packet.h`, `inno_lidar_packet_utils.cpp`).
//!
//! A packet is a common header (magic 0x176A, versions, CRC-32C, size,
//! lidar type, frame start time), the data header (frame index, sub-frame
//! index and sequence, item type, count and size, flags) and blocks. Every
//! block is one firing of 4 (INNO, EN) or 8 (COMPACT) channels. The SDK
//! turns a channel's angles and radius into x (up), y (right), z (forward)
//! and adds a small position correction ("nps adjustment") from a table;
//! hilspy reports x forward, y left, z up.

use super::packet::{Cloud, Decoded, Encoder, Frame, Points};
use super::proto::angle_table::Kind as TableKind;
use super::proto::correction::Kind as CorrKind;
use super::proto::seyond_layout::Block as BlockKind;
use super::proto::{Profile, SeyondLayout};
use super::Model;
use crate::error::{Error, Result};
use crate::message::{now_timestamp, Packet};

const DATA_MAGIC: u16 = 0x176A;
const STATUS_MAGIC: u16 = 0x186B;
const HEADER: usize = 70;
const HEADER_V1: usize = 54;
/// Degrees per angle unit (180 / 32768).
const UNIT_DEG: f64 = 180.0 / 32768.0;
/// The polygon angle of the first column of a POLYGON table.
const POLYGON_MIN: i32 = -8192;
const POLYGON_COLUMNS: usize = 65;
const FACETS: usize = 4;
/// Largest UDP payload of an Ethernet frame.
const MTU_PAYLOAD: usize = 1472;

/// CRC-32C (Castagnoli), reflected, as the SDK's `crc32_do`.
fn crc32c(parts: &[&[u8]]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0x82F6_3B78 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *e = c;
        }
        t
    });
    let mut crc = 0xFFFF_FFFFu32;
    for part in parts {
        for b in *part {
            crc = table[((crc ^ u32::from(*b)) & 0xFF) as usize] ^ (crc >> 8);
        }
    }
    crc ^ 0xFFFF_FFFF
}

/// The checksum of a packet of `size` bytes: everything but the checksum.
fn packet_crc(data: &[u8], size: usize) -> u32 {
    crc32c(&[&data[0..6], &data[10..size]])
}

fn u16_at(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([d[o], d[o + 1]])
}

fn i16_at(d: &[u8], o: usize) -> i16 {
    i16::from_le_bytes([d[o], d[o + 1]])
}

fn u32_at(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}

fn u64_at(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}

/// `len` bits from bit `start` of `d` (LSB first), as GCC packs bitfields.
fn bits(d: &[u8], start: usize, len: usize) -> u64 {
    let mut v = 0u64;
    for i in 0..len {
        let b = start + i;
        v |= u64::from((d[b / 8] >> (b % 8)) & 1) << i;
    }
    v
}

fn put_bits(d: &mut [u8], start: usize, len: usize, v: u64) {
    for i in 0..len {
        let b = start + i;
        let bit = ((v >> i) & 1) as u8;
        d[b / 8] = (d[b / 8] & !(1 << (b % 8))) | (bit << (b % 8));
    }
}

fn signed(v: u64, len: usize) -> i32 {
    let shift = 64 - len;
    ((v << shift) as i64 >> shift) as i32
}

/// Whether `v` fits a signed field of `len` bits.
fn fits(v: i32, len: usize) -> bool {
    let half = 1i32 << (len - 1);
    (-half..half).contains(&v)
}

/// Where a block's fields are (bit offsets within the block, lengths).
#[derive(Clone, Copy, Debug)]
struct Format {
    header: usize,
    point: usize,
    channels: usize,
    /// (h_diff, v_diff) of channels 1..3: bit offset and length.
    h_diff: [(usize, usize); 3],
    v_diff: [(usize, usize); 3],
    /// Bit offsets of scan_id (9 bits), in_roi (2) and facet (3).
    scan_id: usize,
    facet: usize,
    ts: usize,
    scan_idx: usize,
}

const INNO: Format = Format {
    header: 17,
    point: 4,
    channels: 4,
    h_diff: [(73, 9), (82, 10), (92, 11)],
    v_diff: [(103, 8), (111, 9), (120, 9)],
    scan_id: 64,
    facet: 131,
    ts: 4,
    scan_idx: 6,
};

const EN: Format = Format {
    header: 18,
    point: 8,
    channels: 4,
    h_diff: [(48, 11), (59, 11), (70, 12)],
    v_diff: [(82, 10), (92, 10), (102, 10)],
    scan_id: 128,
    facet: 139,
    ts: 4,
    scan_idx: 14,
};

const CO: Format = Format {
    header: 10,
    point: 4,
    channels: 8,
    h_diff: [(0, 0); 3],
    v_diff: [(0, 0); 3],
    scan_id: 64,
    facet: 75,
    ts: 4,
    scan_idx: 6,
};

/// An angle table: (v, h) in angle units.
#[derive(Clone, Debug)]
struct Table {
    kind: TableKind,
    /// POLYGON: sets per facet; GRID: rows.
    sets: usize,
    columns: usize,
    entries: Vec<(i16, i16)>,
}

impl Table {
    fn len(kind: TableKind, sets: usize, columns: usize) -> usize {
        match kind {
            TableKind::Polygon => FACETS * POLYGON_COLUMNS * sets * 8,
            TableKind::Grid => sets * columns,
        }
    }

    /// The (h, v) of the 8 channels of a COMPACT block, None if the block
    /// header points outside the table.
    fn angles(
        &self,
        p_angle: i16,
        scan_id: usize,
        scan_idx: usize,
        facet: usize,
    ) -> Option<[(i16, i16); 8]> {
        let mut out = [(0i16, 0i16); 8];
        match self.kind {
            TableKind::Grid => {
                if scan_id >= self.sets || scan_idx + 8 > self.columns {
                    return None;
                }
                for (r, o) in out.iter_mut().enumerate() {
                    let (v, h) = self.entries[scan_id * self.columns + scan_idx + r];
                    *o = (h, v);
                }
            }
            TableKind::Polygon => {
                if facet >= FACETS {
                    return None;
                }
                let set = scan_id % self.sets;
                let total = (i32::from(p_angle) - POLYGON_MIN).max(0);
                let idx = ((total >> 8) as usize).min(POLYGON_COLUMNS - 2);
                let off = total & 255;
                let off2 = 256 - off;
                let at = |i: usize, r: usize| {
                    self.entries[((facet * POLYGON_COLUMNS + i) * self.sets + set) * 8 + r]
                };
                for (r, o) in out.iter_mut().enumerate() {
                    let (v1, h1) = at(idx, r);
                    let (v2, h2) = at(idx + 1, r);
                    let h = (i32::from(h1) * off2 + i32::from(h2) * off) >> 8;
                    let mut v = (i32::from(v1) * off2 + i32::from(v2) * off) >> 8;
                    // Robin-E1X inset lines: 0.1 degrees above.
                    if scan_id >= self.sets {
                        v += 18;
                    }
                    *o = (h as i16, v as i16);
                }
            }
        }
        Some(out)
    }
}

#[derive(Clone, Debug)]
struct Correction {
    kind: CorrKind,
    unit: f64,
    lines: usize,
    table: Vec<i8>,
}

impl Correction {
    /// The SDK's adjustment of a point at angles (h, v) of `line` (Falcon:
    /// the channel): [x (up), y (right), z (forward)] metres.
    fn adjust(&self, h: i16, v: i16, line: Option<usize>) -> [f64; 3] {
        match self.kind {
            CorrKind::None => [0.0; 3],
            CorrKind::Falcon => {
                let Some(ch) = line.filter(|c| *c < 4) else {
                    return [0.0; 3];
                };
                let vi = ((i32::from(v) / 512 + 6) as u32 & 15) as usize;
                let hi = ((i32::from(h) / 512 + 22) as u32 & 63) as usize;
                let o = ((vi * 64 + hi) * 4 + ch) * 2;
                [
                    f64::from(self.table[o]) * self.unit,
                    0.0,
                    f64::from(self.table[o + 1]) * self.unit,
                ]
            }
            CorrKind::Robin => {
                let Some(line) = line.filter(|l| *l < self.lines) else {
                    return [0.0; 3];
                };
                let ha = i32::from(h) + (27 << 9);
                let hi = ((ha >> 9) & 63).min(62) as usize;
                let off = ha & 511;
                let off2 = 512 - off;
                let mut out = [0.0; 3];
                for (i, o) in out.iter_mut().enumerate() {
                    let u = i32::from(self.table[(line * 64 + hi) * 3 + i]);
                    let w = i32::from(self.table[(line * 64 + hi + 1) * 3 + i]);
                    *o = f64::from((u * off2 + w * off + 256) >> 9) * self.unit;
                }
                out
            }
        }
    }
}

/// The SDK's x (up), y (right), z (forward) of a radius at angles (units).
fn sdk_xyz(r: f64, h: i16, v: i16) -> [f64; 3] {
    let (sv, cv) = (f64::from(v) * UNIT_DEG).to_radians().sin_cos();
    let (sh, ch) = (f64::from(h) * UNIT_DEG).to_radians().sin_cos();
    let t = r * cv;
    [r * sv, t * sh, t * ch]
}

/// Angles of an SDK-frame direction, in (fractional) angle units.
fn angles(p: [f64; 3]) -> (f64, f64) {
    let r = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    let v = (p[0] / r).clamp(-1.0, 1.0).asin().to_degrees();
    let h = p[1].atan2(p[2]).to_degrees();
    (h / UNIT_DEG, v / UNIT_DEG)
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// A validated [`SeyondLayout`].
#[derive(Debug)]
pub(crate) struct Seyond {
    pub(crate) channels: usize,
    block: BlockKind,
    format: Format,
    item_type: u8,
    lidar_type: u8,
    distance_unit: f64,
    v_angle_step: i32,
    table: Option<Table>,
    table_item_type: u8,
    correction: Correction,
    mapping: Vec<usize>,
    facet_lines: usize,
    blocks_per_packet: usize,
    h_step: f64,
    v_step: f64,
    rows_per_channel: usize,
    /// The SDK drops COMPACT polygon points outside +-this (angle units).
    fov_h: Option<i32>,
    /// The table packet a sensor's table came in, served as is.
    table_packet: Option<Vec<u8>>,
}

/// Where an encoder's COMPACT firings aim.
#[derive(Debug, Default)]
pub(crate) struct Slots {
    /// Blocks in firing order: header fields and the angles of each channel.
    blocks: Vec<SlotBlock>,
    /// Lookup grid: cell size (degrees), origin, dimensions and, per cell,
    /// (block, channel) of the slots in it.
    cell: f64,
    origin: (f64, f64),
    dims: (usize, usize),
    cells: Vec<Vec<(u32, u8)>>,
}

#[derive(Clone, Debug)]
struct SlotBlock {
    p_angle: i16,
    scan_id: u16,
    scan_idx: u16,
    facet: u8,
    angles: [(i16, i16); 8],
    lines: [Option<usize>; 8],
}

/// One point of an encoded block.
#[derive(Clone, Copy, Debug)]
struct Point {
    h: i16,
    v: i16,
    radius: u32,
    intensity: u8,
}

/// One block to write.
#[derive(Clone, Debug)]
struct OutBlock {
    h: i16,
    v: i16,
    p_angle: i16,
    scan_id: u16,
    scan_idx: u16,
    facet: u8,
    points: Vec<Option<Point>>,
}

impl Seyond {
    pub(crate) fn new(p: &'static Profile, l: &SeyondLayout) -> Result<Self> {
        let bad = |what: String| Error::Config(format!("LiDAR profile {:?}: {what}", p.name));
        let block = BlockKind::try_from(l.block).map_err(|_| bad("unknown block".into()))?;
        let format = match block {
            BlockKind::Inno => INNO,
            BlockKind::En => EN,
            BlockKind::Compact => CO,
        };
        let byte = |v: u32, what: &str| {
            u8::try_from(v).map_err(|_| bad(format!("{what} {v} is not a u8")))
        };
        if !(l.distance_unit.is_finite() && l.distance_unit > 0.0) {
            return Err(bad("distance_unit must be positive".into()));
        }
        for m in &p.return_modes {
            if !(1..=3).contains(&m.code) || m.returns.len() != if m.code == 1 { 1 } else { 2 } {
                return Err(bad(format!(
                    "return mode {:?}: code 1 has one return, 2 and 3 two",
                    m.name
                )));
            }
        }
        let positive = |x: f64| x.is_finite() && x > 0.0;
        if !positive(l.h_step) || !positive(l.v_step) {
            return Err(bad("h_step and v_step must be positive".into()));
        }
        if !(p.azimuth_start < p.azimuth_end && p.azimuth_start >= -180.0 && p.azimuth_end <= 180.0)
        {
            return Err(bad(
                "needs -180 <= azimuth_start < azimuth_end <= 180".into()
            ));
        }
        let c = l.correction.clone().unwrap_or_default();
        let kind = CorrKind::try_from(c.kind).map_err(|_| bad("unknown correction".into()))?;
        let lines = c.lines as usize;
        let want = match kind {
            CorrKind::None => 0,
            CorrKind::Falcon => 16 * 64 * 4 * 2,
            CorrKind::Robin => lines * 64 * 3,
        };
        if c.table.len() != want || (kind != CorrKind::None && !positive(c.unit)) {
            return Err(bad(format!(
                "a {kind:?} correction needs a {want}-byte table and a positive unit"
            )));
        }
        let mapping: Vec<usize> = l.channel_mapping.iter().map(|m| *m as usize).collect();
        let mut table = None;
        let mut table_item_type = 0;
        let mut fov_h = None;
        if block == BlockKind::Compact {
            let t = l
                .angle_table
                .as_ref()
                .ok_or_else(|| bad("COMPACT blocks need an angle_table".into()))?;
            let tk = TableKind::try_from(t.kind).map_err(|_| bad("unknown angle table".into()))?;
            let (sets, columns) = (t.sets as usize, t.columns as usize);
            if sets == 0 || (tk == TableKind::Grid && columns < 8) {
                return Err(bad(
                    "the angle table has no sets (or under 8 columns)".into()
                ));
            }
            table_item_type = byte(t.item_type, "angle_table.item_type")?;
            if tk == TableKind::Polygon {
                if !positive(t.h_gain.abs()) {
                    return Err(bad("a POLYGON table needs an h_gain".into()));
                }
                fov_h = Some((p.azimuth_start.abs().max(p.azimuth_end.abs()) / UNIT_DEG) as i32);
            }
            table = Some(nominal_table(p, tk, sets, columns, t.h_gain));
        }
        if kind == CorrKind::Robin && mapping.is_empty() {
            return Err(bad("a Robin correction needs a channel_mapping".into()));
        }
        let channels = format.channels;
        let block_size = format.header + format.point * channels;
        let blocks_per_packet = match l.blocks_per_packet as usize {
            0 => (MTU_PAYLOAD - HEADER) / block_size,
            n => n,
        };
        let mut s = Self {
            channels,
            block,
            format,
            item_type: byte(l.item_type, "item_type")?,
            lidar_type: byte(l.lidar_type, "lidar_type")?,
            distance_unit: l.distance_unit,
            v_angle_step: l.v_angle_step,
            table,
            table_item_type,
            correction: Correction {
                kind,
                unit: c.unit,
                lines,
                table: c.table.iter().map(|b| *b as i8).collect(),
            },
            mapping,
            facet_lines: l.facet_lines as usize,
            blocks_per_packet,
            h_step: l.h_step,
            v_step: l.v_step,
            rows_per_channel: (l.rows_per_channel as usize).max(1),
            fov_h,
            table_packet: None,
        };
        if let Some(t) = l.angle_table.as_ref().filter(|t| !t.table.is_empty()) {
            s.set_angle_table(&p.name, &t.table)
                .map_err(|e| bad(format!("angle_table.table: {e}")))?;
        }
        Ok(s)
    }

    pub(crate) fn max_packet_size(&self) -> usize {
        HEADER + self.blocks_per_packet * self.block_size(1)
    }

    fn block_size(&self, returns: usize) -> usize {
        self.format.header + self.format.point * self.channels * returns
    }

    /// Replace the angle table with a sensor's: an InnoDataPacket of the
    /// table's item type, as the sensor serves it and the SDK saves it.
    pub(crate) fn set_angle_table(&mut self, name: &str, data: &[u8]) -> Result<()> {
        let bad = |what: String| Error::Config(format!("{name}: angle table: {what}"));
        let Some(t) = &self.table else {
            return Err(bad("this model's packets carry their angles".into()));
        };
        if data.len() < HEADER || u16_at(data, 0) != DATA_MAGIC {
            return Err(bad("not an InnoDataPacket".into()));
        }
        let size = u32_at(data, 10) as usize;
        let header = if data[2] == 1 { HEADER_V1 } else { HEADER };
        if size > data.len() || size < header + 10 {
            return Err(bad(format!(
                "size {size} does not fit {} bytes",
                data.len()
            )));
        }
        if data[38] != self.table_item_type {
            return Err(bad(format!(
                "item type {} is not {}",
                data[38], self.table_item_type
            )));
        }
        if packet_crc(data, size) != u32_at(data, 6) {
            return Err(bad("checksum mismatch".into()));
        }
        let n = Table::len(t.kind, t.sets, t.columns);
        let start = header + 10;
        if size < start + n * 4 {
            return Err(bad(format!(
                "{} bytes hold under {n} entries",
                size - start
            )));
        }
        let entries = (0..n)
            .map(|i| (i16_at(data, start + 4 * i), i16_at(data, start + 4 * i + 2)))
            .collect();
        self.table = Some(Table {
            entries,
            ..t.clone()
        });
        self.table_packet = Some(data[..size].to_vec());
        Ok(())
    }

    /// The angle table as an InnoDataPacket (the sensor's format).
    pub(crate) fn angle_table_packet(&self) -> Option<Vec<u8>> {
        let t = self.table.as_ref()?;
        if let Some(p) = &self.table_packet {
            return Some(p.clone());
        }
        let mut d = vec![0u8; HEADER + 10 + t.entries.len() * 4 + 512];
        d[HEADER] = 0;
        d[HEADER + 1] = 1;
        for (i, (v, h)) in t.entries.iter().enumerate() {
            let o = HEADER + 10 + 4 * i;
            d[o..o + 2].copy_from_slice(&v.to_le_bytes());
            d[o + 2..o + 4].copy_from_slice(&h.to_le_bytes());
        }
        let size = d.len();
        self.write_header(&mut d, 0.0, 0, 0, 0, self.table_item_type, 1, 0, 0);
        put_bits(&mut d[38..42], 8, 24, 1);
        d[42..44].copy_from_slice(&0u16.to_le_bytes());
        finish(&mut d, size);
        Some(d)
    }

    /// The scan line the corrections of a channel use.
    fn line(&self, scan_id: usize, ch: usize, facet: usize) -> Option<usize> {
        match self.correction.kind {
            CorrKind::None => None,
            CorrKind::Falcon => Some(ch),
            CorrKind::Robin => {
                let sets = self.table.as_ref().map_or(usize::MAX, |t| match t.kind {
                    TableKind::Polygon => t.sets,
                    TableKind::Grid => usize::MAX,
                });
                let i = (scan_id % sets) * self.channels + ch;
                self.mapping.get(i).map(|m| m + facet * self.facet_lines)
            }
        }
    }

    pub(crate) fn decode(
        &self,
        model: &Model,
        data: &[u8],
        received: Option<f64>,
    ) -> Result<Decoded> {
        let name = model.name();
        let modes = &model.profile.return_modes;
        let empty = |timestamp: i64| Decoded {
            timestamp,
            return_mode: &modes[0],
            rpm: None,
            sequence: None,
            cloud: Cloud::default(),
            groups: Vec::new(),
            frame: Frame::None,
        };
        let received = (received.unwrap_or_else(now_timestamp) * 1e9).round() as i64;
        if data.len() < 26 {
            return Err(Error::decode(format!(
                "a {}-byte packet is not a {name} packet",
                data.len()
            )));
        }
        let magic = u16_at(data, 0);
        if magic == STATUS_MAGIC {
            return Ok(empty(received));
        }
        if magic != DATA_MAGIC {
            return Err(Error::decode(format!(
                "not a {name} packet: magic 0x{magic:04X}, not 0x{DATA_MAGIC:04X}"
            )));
        }
        let header = if data[2] == 1 { HEADER_V1 } else { HEADER };
        let size = u32_at(data, 10) as usize;
        if size < header || size > data.len() {
            return Err(Error::decode(format!(
                "{name}: packet size {size} does not fit {} bytes",
                data.len()
            )));
        }
        if packet_crc(data, size) != u32_at(data, 6) {
            return Err(Error::decode(format!("{name}: checksum mismatch")));
        }
        let item_type = data[38];
        if item_type != self.item_type {
            // Messages, angle tables and the other packets of the port.
            return Ok(empty(received));
        }
        if data[15] != self.lidar_type {
            return Err(Error::decode(format!(
                "{name}: lidar type {}, not {}",
                data[15], self.lidar_type
            )));
        }
        let items = (u32_at(data, 38) >> 8) as usize;
        let item_size = usize::from(u16_at(data, 42));
        let flags = u16_at(data, 48);
        let code = u32::from((flags >> 2) & 7);
        let return_mode = modes
            .iter()
            .find(|m| m.code == code)
            .ok_or_else(|| Error::decode(format!("{name}: unknown multi-return mode {code}")))?;
        let returns = return_mode.returns.len();
        let bs = self.block_size(returns);
        if item_size != bs || size != header + items * bs {
            return Err(Error::decode(format!(
                "{name}: {items} items of {item_size} bytes in {size} bytes; \
                 a {returns}-return block is {bs} bytes"
            )));
        }
        let long_distance = (flags >> 13) & 1;
        let use_reflectance = flags & 2 != 0;
        let start_us = f64::from_le_bytes(data[16..24].try_into().unwrap());
        let start = (start_us * 1e3).round() as i64;
        let frame = u64_at(data, 26);
        let fmt = self.format;
        let (min, max) = (model.profile.min_range, model.profile.max_range);
        let mut cloud = Cloud::default();
        let mut first_time = None;
        for b in 0..items {
            let blk = &data[header + b * bs..header + (b + 1) * bs];
            let ts = i64::from(u16_at(blk, fmt.ts));
            let t = start + ts * 10_000;
            first_time.get_or_insert(t);
            let scan_id = bits(blk, fmt.scan_id, 9) as usize;
            let facet = bits(blk, fmt.facet, 3) as usize;
            let mut ang = [(0i16, 0i16); 8];
            if self.block == BlockKind::Compact {
                let Some(t) = self.table.as_ref().and_then(|t| {
                    t.angles(
                        i16_at(blk, 0),
                        scan_id,
                        usize::from(u16_at(blk, fmt.scan_idx)),
                        facet,
                    )
                }) else {
                    continue;
                };
                ang = t;
            } else {
                let (h, v) = (i16_at(blk, 0), i16_at(blk, 2));
                ang[0] = (h, v);
                for (c, a) in ang.iter_mut().enumerate().take(4).skip(1) {
                    let (ho, hl) = fmt.h_diff[c - 1];
                    let (vo, vl) = fmt.v_diff[c - 1];
                    let hd = signed(bits(blk, ho, hl), hl);
                    let vd = signed(bits(blk, vo, vl), vl);
                    *a = (
                        (i32::from(h) + hd) as i16,
                        (i32::from(v) + vd + c as i32 * self.v_angle_step) as i16,
                    );
                }
            }
            for (ch, &(h, v)) in ang.iter().enumerate().take(self.channels) {
                if let Some(f) = self.fov_h {
                    if i32::from(h) < -f || i32::from(h) > f {
                        continue;
                    }
                }
                let line = self.line(scan_id, ch, facet);
                for m in 0..returns {
                    let o = fmt.header + (ch + m * self.channels) * fmt.point;
                    let (radius, intensity) = match self.block {
                        BlockKind::Inno => {
                            let w = u32_at(blk, o);
                            ((w & 0x1FFFF) << long_distance, (w >> 17) & 0xFF)
                        }
                        BlockKind::En => {
                            let w = u32_at(blk, o + 4);
                            let i = if use_reflectance {
                                u16_at(blk, o)
                            } else {
                                u16_at(blk, o + 2)
                            };
                            ((w >> 8) & 0x7FFFF, u32::from(i).min(255))
                        }
                        BlockKind::Compact => {
                            let w = u32_at(blk, o);
                            ((w >> 12) & 0x3FFFF, (w & 0xFFF).min(255))
                        }
                    };
                    if radius == 0 {
                        continue;
                    }
                    let r = f64::from(radius) * self.distance_unit;
                    if r < min || r > max {
                        continue;
                    }
                    let mut p = sdk_xyz(r, h, v);
                    let a = self.correction.adjust(h, v, line);
                    for i in 0..3 {
                        p[i] += a[i];
                    }
                    cloud.x.push(p[2] as f32);
                    cloud.y.push(-p[1] as f32);
                    cloud.z.push(p[0] as f32);
                    cloud.intensity.push(intensity as u8);
                    cloud.channel.push(ch as u16);
                    cloud
                        .azimuth
                        .push((f64::from(h) * UNIT_DEG).rem_euclid(360.0) as f32);
                    cloud.distance.push(r as f32);
                    cloud.ret.push(m as u8);
                    cloud.time.push(t);
                }
            }
        }
        Ok(Decoded {
            timestamp: start,
            return_mode,
            rpm: None,
            sequence: Some(u32::from(u16_at(data, 36))),
            cloud,
            groups: vec![(0, f64::NAN, first_time.unwrap_or(start))],
            frame: Frame::Index(frame),
        })
    }

    /// The firing slots of COMPACT blocks.
    pub(crate) fn slots(&self, model: &Model) -> Slots {
        let Some(t) = &self.table else {
            return Slots::default();
        };
        let p = model.profile;
        let in_fov = |(h, v): (i16, i16)| {
            let (h, v) = (f64::from(h) * UNIT_DEG, f64::from(v) * UNIT_DEG);
            (p.azimuth_start..=p.azimuth_end).contains(&h)
                && (p.elevation_start..=p.elevation_end).contains(&v)
        };
        let mut blocks = Vec::new();
        let mut push = |b: SlotBlock| {
            if b.angles.iter().any(|a| in_fov(*a)) {
                blocks.push(b);
            }
        };
        match t.kind {
            TableKind::Grid => {
                for row in 0..t.sets {
                    for base in (0..=t.columns - 8).step_by(8) {
                        let Some(angles) = t.angles(0, row, base, 0) else {
                            continue;
                        };
                        push(SlotBlock {
                            p_angle: 0,
                            scan_id: row as u16,
                            scan_idx: base as u16,
                            facet: 0,
                            angles,
                            lines: [None; 8],
                        });
                    }
                }
            }
            TableKind::Polygon => {
                // Polygon angle per column: the h_step of the table's
                // horizontal gain at the centre.
                let h_at = |pa: i16| t.angles(pa, 0, 0, 0).map_or(0.0, |a| f64::from(a[0].0));
                let gain = ((h_at(256) - h_at(-256)) / 512.0).abs().max(1e-3);
                let step = (self.h_step / UNIT_DEG / gain).round().max(1.0) as i32;
                let max = -POLYGON_MIN - 1;
                let mut col = 0u16;
                let mut pa = POLYGON_MIN;
                while pa <= max {
                    for facet in 0..FACETS {
                        for set in 0..t.sets {
                            let Some(angles) = t.angles(pa as i16, set, 0, facet) else {
                                continue;
                            };
                            let mut lines = [None; 8];
                            for (ch, l) in lines.iter_mut().enumerate() {
                                *l = self.line(set, ch, facet);
                            }
                            push(SlotBlock {
                                p_angle: pa as i16,
                                scan_id: set as u16,
                                scan_idx: col,
                                facet: facet as u8,
                                angles,
                                lines,
                            });
                        }
                    }
                    pa += step;
                    col = col.wrapping_add(1);
                }
            }
        }
        // Lookup grid over (h, v) degrees.
        let cell = self.h_step.max(self.v_step) * 2.0;
        let origin = (p.azimuth_start - cell, p.elevation_start - cell);
        let dims = (
            ((p.azimuth_end - origin.0) / cell).ceil() as usize + 2,
            ((p.elevation_end - origin.1) / cell).ceil() as usize + 2,
        );
        let mut cells = vec![Vec::new(); dims.0 * dims.1];
        for (bi, b) in blocks.iter().enumerate() {
            for (ch, (h, v)) in b.angles.iter().enumerate() {
                if !in_fov((*h, *v)) {
                    continue;
                }
                let cx = ((f64::from(*h) * UNIT_DEG - origin.0) / cell) as usize;
                let cy = ((f64::from(*v) * UNIT_DEG - origin.1) / cell) as usize;
                cells[cy.min(dims.1 - 1) * dims.0 + cx.min(dims.0 - 1)].push((bi as u32, ch as u8));
            }
        }
        Slots {
            blocks,
            cell,
            origin,
            dims,
            cells,
        }
    }

    /// The SDK-frame target, angles and radius of a point sent on `line`,
    /// pre-compensating the correction the SDK adds.
    fn aim(&self, target: [f64; 3], line: Option<usize>) -> (i16, i16, f64) {
        let mut q = target;
        for _ in 0..4 {
            let (h, v) = angles(q);
            let a = self
                .correction
                .adjust(h.round() as i16, v.round() as i16, line);
            q = sub(target, a);
        }
        let (h, v) = angles(q);
        let (h, v) = (h.round() as i16, v.round() as i16);
        let a = self.correction.adjust(h, v, line);
        let dir = sdk_xyz(1.0, h, v);
        (h, v, dot(sub(target, a), dir))
    }

    fn raw_radius(&self, r: f64) -> Option<u32> {
        let max = match self.block {
            BlockKind::Inno => 0x1FFFF,
            BlockKind::En => 0x7FFFF,
            BlockKind::Compact => 0x3FFFF,
        };
        let raw = (r / self.distance_unit).round();
        (raw >= 1.0 && raw <= f64::from(max)).then_some(raw as u32)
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
        let intensity_of = |i: usize| {
            intensity.map_or(0, |v| {
                v[if v.len() == 1 { 0 } else { i }]
                    .round()
                    .clamp(0.0, 255.0) as u8
            })
        };
        // Points inside the field of view, in the SDK's frame.
        let mut kept: Vec<([f64; 3], f64, f64, f64, u8)> = Vec::with_capacity(x.len());
        for i in 0..x.len() {
            let t = [z[i], -y[i], x[i]];
            let r = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
            if !(r >= min && r <= max) {
                continue;
            }
            let (h, v) = angles(t);
            let (h, v) = (h * UNIT_DEG, v * UNIT_DEG);
            if !((p.azimuth_start..=p.azimuth_end).contains(&h)
                && (p.elevation_start..=p.elevation_end).contains(&v))
            {
                continue;
            }
            kept.push((t, r, h, v, intensity_of(i)));
        }
        let blocks = if self.block == BlockKind::Compact {
            self.compact_blocks(enc, &kept)
        } else {
            self.diff_blocks(p, &kept)
        };
        self.packets(enc, blocks, timestamp)
    }

    /// INNO and EN blocks: each point keeps its own angles (to the angle
    /// unit), after keeping the nearest point per grid cell.
    fn diff_blocks(&self, p: &Profile, kept: &[([f64; 3], f64, f64, f64, u8)]) -> Vec<OutBlock> {
        let cols = ((p.azimuth_end - p.azimuth_start) / self.h_step).ceil() as usize + 1;
        let rows = ((p.elevation_end - p.elevation_start) / self.v_step).ceil() as usize + 1;
        let mut grid = vec![u32::MAX; cols * rows];
        for (i, k) in kept.iter().enumerate() {
            let c = ((k.2 - p.azimuth_start) / self.h_step) as usize;
            let r = ((k.3 - p.elevation_start) / self.v_step) as usize;
            let cell = &mut grid[r.min(rows - 1) * cols + c.min(cols - 1)];
            if *cell == u32::MAX || k.1 < kept[*cell as usize].1 {
                *cell = i as u32;
            }
        }
        let m = self.rows_per_channel;
        let block_rows = rows.div_ceil(4 * m) * m;
        let nch = self.channels;
        let sets = self.mapping.len() / nch;
        let mut out = Vec::new();
        // Top to bottom, then left to right, as the scanner sweeps.
        for br in (0..block_rows).rev() {
            let (scan_id, facet) = match self.correction.kind {
                CorrKind::Robin if sets > 0 => (br % sets, (br / sets) % FACETS),
                _ => (br % 512, 0),
            };
            for col in 0..cols {
                let mut pts: [Option<(i16, i16, f64, u8)>; 4] = [None; 4];
                for (ch, slot) in pts.iter_mut().enumerate() {
                    let row = (br / m) * 4 * m + ch * m + br % m;
                    if row >= rows {
                        continue;
                    }
                    let i = grid[row * cols + col];
                    if i == u32::MAX {
                        continue;
                    }
                    let k = kept[i as usize];
                    let (h, v, r) = self.aim(k.0, self.line(scan_id, ch, facet));
                    *slot = Some((h, v, r, k.4));
                }
                self.pack(&pts, scan_id, facet, col, &mut out);
            }
        }
        out
    }

    /// Write the channels of one INNO/EN block; a channel whose angles do
    /// not fit the header's differences goes to a block of its own.
    fn pack(
        &self,
        pts: &[Option<(i16, i16, f64, u8)>; 4],
        scan_id: usize,
        facet: usize,
        col: usize,
        out: &mut Vec<OutBlock>,
    ) {
        let fmt = self.format;
        let Some(first) = pts.iter().position(Option::is_some) else {
            return;
        };
        let header =
            |ch: usize, h: i16, v: i16| (h, (i32::from(v) - ch as i32 * self.v_angle_step) as i16);
        let (h0, v0) = {
            let (h, v, ..) = pts[first].unwrap();
            header(first, h, v)
        };
        let new_block = |h, v| OutBlock {
            h,
            v,
            p_angle: 0,
            scan_id: scan_id as u16,
            scan_idx: col as u16,
            facet: facet as u8,
            points: vec![None; 4],
        };
        let mut block = new_block(h0, v0);
        let mut alone = Vec::new();
        for (ch, pt) in pts.iter().enumerate() {
            let Some((h, v, r, i)) = *pt else { continue };
            let Some(radius) = self.raw_radius(r) else {
                continue;
            };
            let point = Point {
                h,
                v,
                radius,
                intensity: i,
            };
            let ok = ch == 0 && (h, v) == (h0, v0)
                || ch > 0 && {
                    let hd = i32::from(h) - i32::from(h0);
                    let vd = i32::from(v) - i32::from(v0) - ch as i32 * self.v_angle_step;
                    fits(hd, fmt.h_diff[ch - 1].1) && fits(vd, fmt.v_diff[ch - 1].1)
                };
            if ok {
                block.points[ch] = Some(point);
            } else {
                let (bh, bv) = header(ch, h, v);
                let mut b = new_block(bh, bv);
                b.points[ch] = Some(point);
                alone.push(b);
            }
        }
        out.push(block);
        out.extend(alone);
    }

    /// COMPACT blocks: each point goes to the nearest slot of the angle
    /// table, the nearest point per slot.
    fn compact_blocks(
        &self,
        enc: &Encoder,
        kept: &[([f64; 3], f64, f64, f64, u8)],
    ) -> Vec<OutBlock> {
        let Some(s) = enc.slots.as_ref() else {
            return Vec::new();
        };
        let mut best: Vec<[Option<(f64, u8)>; 8]> = vec![[None; 8]; s.blocks.len()];
        for k in kept {
            let (h, v) = (k.2, k.3);
            let cx = ((h - s.origin.0) / s.cell) as isize;
            let cy = ((v - s.origin.1) / s.cell) as isize;
            let cos_v = v.to_radians().cos();
            let mut nearest = None;
            let mut dist = s.cell * s.cell;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (x, y) = (cx + dx, cy + dy);
                    if x < 0 || y < 0 || x as usize >= s.dims.0 || y as usize >= s.dims.1 {
                        continue;
                    }
                    for &(b, ch) in &s.cells[y as usize * s.dims.0 + x as usize] {
                        let (sh, sv) = s.blocks[b as usize].angles[ch as usize];
                        let dh = (f64::from(sh) * UNIT_DEG - h) * cos_v;
                        let dv = f64::from(sv) * UNIT_DEG - v;
                        let d = dh * dh + dv * dv;
                        if d < dist {
                            dist = d;
                            nearest = Some((b as usize, ch as usize));
                        }
                    }
                }
            }
            let Some((b, ch)) = nearest else { continue };
            let blk = &s.blocks[b];
            let (sh, sv) = blk.angles[ch];
            let a = self.correction.adjust(sh, sv, blk.lines[ch]);
            let r = dot(sub(k.0, a), sdk_xyz(1.0, sh, sv));
            let slot = &mut best[b][ch];
            if slot.is_none_or(|(d, _)| r < d) {
                *slot = Some((r, k.4));
            }
        }
        let mut out = Vec::new();
        for (b, pts) in s.blocks.iter().zip(best) {
            if pts.iter().all(Option::is_none) {
                continue;
            }
            out.push(OutBlock {
                h: 0,
                v: 0,
                p_angle: b.p_angle,
                scan_id: b.scan_id,
                scan_idx: b.scan_idx,
                facet: b.facet,
                points: pts
                    .iter()
                    .enumerate()
                    .map(|(ch, p)| {
                        let (r, i) = (*p)?;
                        Some(Point {
                            h: b.angles[ch].0,
                            v: b.angles[ch].1,
                            radius: self.raw_radius(r)?,
                            intensity: i,
                        })
                    })
                    .collect(),
            });
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn write_header(
        &self,
        d: &mut [u8],
        start: f64,
        frame: u64,
        sub_idx: u16,
        sub_seq: u16,
        item_type: u8,
        items: u32,
        item_size: u16,
        flags: u16,
    ) {
        d[0..2].copy_from_slice(&DATA_MAGIC.to_le_bytes());
        d[2] = 4;
        d[3] = 0;
        d[14] = 0;
        d[15] = self.lidar_type;
        d[16..24].copy_from_slice(&(start * 1e6).to_le_bytes());
        d[24] = 3; // INNO_LIDAR_MODE_WORK_NORMAL
        d[25] = 2; // INNO_LIDAR_STATUS_NORMAL
        d[26..34].copy_from_slice(&frame.to_le_bytes());
        d[34..36].copy_from_slice(&sub_idx.to_le_bytes());
        d[36..38].copy_from_slice(&sub_seq.to_le_bytes());
        d[38..42].copy_from_slice(&(u32::from(item_type) | (items << 8)).to_le_bytes());
        d[42..44].copy_from_slice(&item_size.to_le_bytes());
        d[48..50].copy_from_slice(&flags.to_le_bytes());
    }

    fn packets(
        &self,
        enc: &mut Encoder,
        blocks: Vec<OutBlock>,
        timestamp: f64,
    ) -> Result<Vec<Packet>> {
        let period = 60.0 / enc.rpm;
        let fmt = self.format;
        let bs = self.block_size(1);
        let n = blocks.len();
        let chunks: Vec<&[OutBlock]> = if n == 0 {
            vec![&[]]
        } else {
            blocks.chunks(self.blocks_per_packet).collect()
        };
        // ts_10us is a u16: blocks of a frame span at most 655 ms.
        let span = period.min(0.655);
        let mut packets = Vec::with_capacity(chunks.len());
        let last = chunks.len() - 1;
        for (pi, chunk) in chunks.iter().enumerate() {
            let size = HEADER + chunk.len() * bs;
            let mut d = vec![0u8; size];
            let mut flags = (u16::from(enc.return_code) & 7) << 2 | 1 << 8;
            if self.block == BlockKind::En {
                flags |= 2;
            }
            if pi == 0 {
                flags |= 1 << 11;
            }
            if pi == last {
                flags |= 1 << 7;
            }
            self.write_header(
                &mut d,
                timestamp,
                enc.frame,
                pi as u16,
                enc.sequence as u16,
                self.item_type,
                chunk.len() as u32,
                bs as u16,
                flags,
            );
            let first = pi * self.blocks_per_packet;
            for (j, b) in chunk.iter().enumerate() {
                let o = HEADER + j * bs;
                let blk = &mut d[o..o + bs];
                let ts = ((first + j) as f64 / n.max(1) as f64 * span * 1e5).round() as u16;
                blk[fmt.ts..fmt.ts + 2].copy_from_slice(&ts.to_le_bytes());
                blk[fmt.scan_idx..fmt.scan_idx + 2].copy_from_slice(&b.scan_idx.to_le_bytes());
                put_bits(blk, fmt.scan_id, 9, u64::from(b.scan_id));
                put_bits(blk, fmt.facet, 3, u64::from(b.facet));
                if self.block == BlockKind::Compact {
                    blk[0..2].copy_from_slice(&b.p_angle.to_le_bytes());
                } else {
                    blk[0..2].copy_from_slice(&b.h.to_le_bytes());
                    blk[2..4].copy_from_slice(&b.v.to_le_bytes());
                    for c in 1..4 {
                        let (hd, vd) = match b.points[c] {
                            Some(pt) => (
                                i32::from(pt.h) - i32::from(b.h),
                                i32::from(pt.v) - i32::from(b.v) - c as i32 * self.v_angle_step,
                            ),
                            None => (0, 0),
                        };
                        let (ho, hl) = fmt.h_diff[c - 1];
                        let (vo, vl) = fmt.v_diff[c - 1];
                        put_bits(blk, ho, hl, hd as u64);
                        put_bits(blk, vo, vl, vd as u64);
                    }
                }
                for (ch, pt) in b.points.iter().enumerate() {
                    let Some(pt) = pt else { continue };
                    let o = fmt.header + ch * fmt.point;
                    match self.block {
                        BlockKind::Inno => {
                            let w = pt.radius | u32::from(pt.intensity) << 17;
                            blk[o..o + 4].copy_from_slice(&w.to_le_bytes());
                        }
                        BlockKind::En => {
                            let i = u16::from(pt.intensity).to_le_bytes();
                            blk[o..o + 2].copy_from_slice(&i);
                            blk[o + 2..o + 4].copy_from_slice(&i);
                            blk[o + 4..o + 8].copy_from_slice(&(pt.radius << 8).to_le_bytes());
                        }
                        BlockKind::Compact => {
                            let w = u32::from(pt.intensity) | pt.radius << 12;
                            blk[o..o + 4].copy_from_slice(&w.to_le_bytes());
                        }
                    }
                }
            }
            finish(&mut d, size);
            enc.sequence = enc.sequence.wrapping_add(1);
            packets.push(Packet {
                data: d,
                timestamp: Some(timestamp + first as f64 / n.max(1) as f64 * span),
                ..Packet::default()
            });
        }
        enc.frame += 1;
        Ok(packets)
    }
}

/// Write the size and checksum.
pub(super) fn finish(d: &mut [u8], size: usize) {
    d[10..14].copy_from_slice(&(size as u32).to_le_bytes());
    let crc = packet_crc(d, size);
    d[6..10].copy_from_slice(&crc.to_le_bytes());
}

/// A regular angle table over the profile's field of view, for sensors
/// whose own table is not at hand.
fn nominal_table(p: &Profile, kind: TableKind, sets: usize, columns: usize, h_gain: f64) -> Table {
    let units = |deg: f64| (deg / UNIT_DEG).round().clamp(-32768.0, 32767.0) as i16;
    let (el0, el1) = (p.elevation_start, p.elevation_end);
    let mut entries = Vec::with_capacity(Table::len(kind, sets, columns));
    match kind {
        TableKind::Polygon => {
            let lines = (FACETS * sets * 8) as f64;
            for facet in 0..FACETS {
                for i in 0..POLYGON_COLUMNS {
                    let p_deg = f64::from(POLYGON_MIN + (i as i32) * 256) * UNIT_DEG;
                    for set in 0..sets {
                        for ch in 0..8 {
                            // Lines from the top: facets interleave.
                            let line = ((set * 8 + ch) * FACETS + facet) as f64;
                            let v = el1 - (line + 0.5) * (el1 - el0) / lines;
                            entries.push((units(v), units(h_gain * p_deg)));
                        }
                    }
                }
            }
        }
        TableKind::Grid => {
            let (az0, az1) = (p.azimuth_start, p.azimuth_end);
            for row in 0..sets {
                let v = el1 - (row as f64 + 0.5) * (el1 - el0) / sets as f64;
                for col in 0..columns {
                    let h = az0 + (col as f64 + 0.5) * (az1 - az0) / columns as f64;
                    entries.push((units(v), units(h)));
                }
            }
        }
    }
    Table {
        kind,
        sets,
        columns,
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_matches_the_sdk() {
        // The SDK's table: crc32c of "123456789" is 0xE3069283.
        assert_eq!(crc32c(&[b"123456789"]), 0xE306_9283);
        assert_eq!(crc32c(&[b"1234", b"56789"]), 0xE306_9283);
    }

    #[test]
    fn bitfields_round_trip() {
        let mut d = [0u8; 18];
        put_bits(&mut d, 48, 11, (-1i32) as u64);
        assert_eq!(&d[6..8], &[0xFF, 0x07]);
        assert_eq!(signed(bits(&d, 48, 11), 11), -1);
        put_bits(&mut d, 102, 10, 300);
        assert_eq!(signed(bits(&d, 102, 10), 10), 300);
        assert!(fits(255, 9) && !fits(256, 9) && fits(-256, 9));
    }
}
