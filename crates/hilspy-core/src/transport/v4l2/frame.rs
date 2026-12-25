//! The raw video formats of `v4l2://`, the conversions between them, and
//! JPEG / PNG images, in plain Rust.
//!
//! Every conversion goes through 8-bit RGB. YUV is BT.601 in the limited
//! (video) range, which V4L2 clients assume for these formats; `GRAY8` is
//! full-range luma.

use crate::error::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Rgb,
    Bgr,
    Rgba,
    Bgra,
    Rgbx,
    Bgrx,
    Gray8,
    I420,
    Nv12,
    Yuy2,
    Uyvy,
}

use Format::*;

/// The formats a packet can hold, as the error messages name them.
pub(crate) const INPUTS: &str = "RGB, BGR, RGBA, BGRA, RGBx, BGRx, GRAY8, I420, NV12, YUY2, UYVY";
/// The formats a device can receive.
pub(crate) const OUTPUTS: &str = "YUY2, UYVY, RGB, BGR, GRAY8, I420, NV12";

const fn fourcc(code: &[u8; 4]) -> u32 {
    (code[0] as u32) | (code[1] as u32) << 8 | (code[2] as u32) << 16 | (code[3] as u32) << 24
}

fn half(n: usize) -> usize {
    n.div_ceil(2)
}

/// `n` rounded up to a multiple of 4, GStreamer's row alignment.
fn round4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

impl Format {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_uppercase().as_str() {
            "RGB" => Rgb,
            "BGR" => Bgr,
            "RGBA" => Rgba,
            "BGRA" => Bgra,
            "RGBX" => Rgbx,
            "BGRX" => Bgrx,
            "GRAY8" => Gray8,
            "I420" => I420,
            "NV12" => Nv12,
            "YUY2" | "YUYV" => Yuy2,
            "UYVY" => Uyvy,
            _ => return None,
        })
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Rgb => "RGB",
            Bgr => "BGR",
            Rgba => "RGBA",
            Bgra => "BGRA",
            Rgbx => "RGBx",
            Bgrx => "BGRx",
            Gray8 => "GRAY8",
            I420 => "I420",
            Nv12 => "NV12",
            Yuy2 => "YUY2",
            Uyvy => "UYVY",
        }
    }

    /// The V4L2 pixel format of an output format; `None` for the formats a
    /// device does not receive.
    pub(crate) fn fourcc(self) -> Option<u32> {
        Some(match self {
            Yuy2 => fourcc(b"YUYV"),
            Uyvy => fourcc(b"UYVY"),
            Rgb => fourcc(b"RGB3"),
            Bgr => fourcc(b"BGR3"),
            Gray8 => fourcc(b"GREY"),
            I420 => fourcc(b"YU12"),
            Nv12 => fourcc(b"NV12"),
            Rgba | Bgra | Rgbx | Bgrx => return None,
        })
    }

    pub(crate) fn is_yuv(self) -> bool {
        matches!(self, I420 | Nv12 | Yuy2 | Uyvy)
    }

    /// Bytes per row and rows of each plane of a `w` x `h` frame, rows not
    /// padded.
    pub(crate) fn planes(self, w: usize, h: usize) -> Vec<(usize, usize)> {
        match self {
            Rgb | Bgr => vec![(3 * w, h)],
            Rgba | Bgra | Rgbx | Bgrx => vec![(4 * w, h)],
            Gray8 => vec![(w, h)],
            Yuy2 | Uyvy => vec![(4 * half(w), h)],
            I420 => vec![(w, h), (half(w), half(h)), (half(w), half(h))],
            Nv12 => vec![(w, h), (2 * half(w), half(h))],
        }
    }

    /// The row stride of each plane in GStreamer's default layout.
    fn gst_strides(self, w: usize) -> Vec<usize> {
        match self {
            Rgba | Bgra | Rgbx | Bgrx => vec![4 * w],
            I420 => vec![round4(w), round4(half(w)), round4(half(w))],
            Nv12 => vec![round4(w), round4(w)],
            _ => self
                .planes(w, 1)
                .iter()
                .map(|(row, _)| round4(*row))
                .collect(),
        }
    }

    /// The size of a tightly packed `w` x `h` frame.
    pub(crate) fn size(self, w: usize, h: usize) -> usize {
        self.planes(w, h).iter().map(|(row, rows)| row * rows).sum()
    }

    /// A frame of `data` as tightly packed planes: as it is, or with the
    /// rows of GStreamer's default layout unpadded.
    pub(crate) fn packed<'a>(
        self,
        data: &'a [u8],
        w: usize,
        h: usize,
    ) -> Result<std::borrow::Cow<'a, [u8]>> {
        let planes = self.planes(w, h);
        let packed = self.size(w, h);
        if data.len() == packed {
            return Ok(data.into());
        }
        let strides = self.gst_strides(w);
        let padded: usize = planes
            .iter()
            .zip(&strides)
            .map(|((_, rows), stride)| rows * stride)
            .sum();
        if data.len() != padded {
            return Err(Error::InvalidPacket(format!(
                "a {w}x{h} {} frame is {}, not {} bytes",
                self.name(),
                if padded == packed {
                    packed.to_string()
                } else {
                    format!("{packed} (or {padded})")
                },
                data.len()
            )));
        }
        let mut out = Vec::with_capacity(packed);
        let mut src = data;
        for ((row, rows), stride) in planes.into_iter().zip(strides) {
            for _ in 0..rows {
                out.extend_from_slice(&src[..row]);
                src = &src[stride..];
            }
        }
        Ok(out.into())
    }
}

/// An 8-bit RGB image, rows packed.
#[derive(Debug)]
pub(crate) struct Rgb8 {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) data: Vec<u8>,
}

fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

fn cb(r: i32, g: i32, b: i32) -> i32 {
    ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128
}

fn cr(r: i32, g: i32, b: i32) -> i32 {
    ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128
}

fn rgb_of(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c = 298 * (y as i32 - 16);
    let (d, e) = (u as i32 - 128, v as i32 - 128);
    [
        clamp((c + 409 * e + 128) >> 8),
        clamp((c - 100 * d - 208 * e + 128) >> 8),
        clamp((c + 516 * d + 128) >> 8),
    ]
}

impl Rgb8 {
    pub(crate) fn black(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![0; 3 * width * height],
        }
    }

    fn at(&self, x: usize, y: usize) -> (i32, i32, i32) {
        let i = 3 * (y * self.width + x);
        let p = &self.data[i..i + 3];
        (p[0] as i32, p[1] as i32, p[2] as i32)
    }

    /// A tightly packed frame of `format` as RGB.
    pub(crate) fn from_frame(format: Format, data: &[u8], w: usize, h: usize) -> Self {
        let mut out = Vec::with_capacity(3 * w * h);
        match format {
            Rgb => out.extend_from_slice(data),
            Bgr => data
                .as_chunks::<3>()
                .0
                .iter()
                .for_each(|p| out.extend([p[2], p[1], p[0]])),
            Rgba | Rgbx => data
                .as_chunks::<4>()
                .0
                .iter()
                .for_each(|p| out.extend(&p[..3])),
            Bgra | Bgrx => data
                .as_chunks::<4>()
                .0
                .iter()
                .for_each(|p| out.extend([p[2], p[1], p[0]])),
            Gray8 => data.iter().for_each(|&g| out.extend([g, g, g])),
            Yuy2 | Uyvy => {
                let (y0, u, y1, v) = if format == Yuy2 {
                    (0, 1, 2, 3)
                } else {
                    (1, 0, 3, 2)
                };
                let row = 4 * half(w);
                for line in data.chunks_exact(row).take(h) {
                    for x in 0..w {
                        let m = &line[4 * (x / 2)..4 * (x / 2) + 4];
                        let y = if x % 2 == 0 { m[y0] } else { m[y1] };
                        out.extend(rgb_of(y, m[u], m[v]));
                    }
                }
            }
            I420 | Nv12 => {
                let (cw, ch) = (half(w), half(h));
                let (luma, chroma) = data.split_at(w * h);
                for y in 0..h {
                    for x in 0..w {
                        let c = (y / 2) * cw + x / 2;
                        let (u, v) = if format == I420 {
                            (chroma[c], chroma[cw * ch + c])
                        } else {
                            (chroma[2 * c], chroma[2 * c + 1])
                        };
                        out.extend(rgb_of(luma[y * w + x], u, v));
                    }
                }
            }
        }
        Self {
            width: w,
            height: h,
            data: out,
        }
    }

    /// The image as a tightly packed frame of `format`.
    pub(crate) fn to_frame(&self, format: Format) -> Vec<u8> {
        let (w, h) = (self.width, self.height);
        let mut out = Vec::with_capacity(format.size(w, h));
        match format {
            Rgb => out.extend_from_slice(&self.data),
            Bgr => self
                .data
                .as_chunks::<3>()
                .0
                .iter()
                .for_each(|p| out.extend([p[2], p[1], p[0]])),
            Rgba | Rgbx => self
                .data
                .as_chunks::<3>()
                .0
                .iter()
                .for_each(|p| out.extend([p[0], p[1], p[2], 255])),
            Bgra | Bgrx => self
                .data
                .as_chunks::<3>()
                .0
                .iter()
                .for_each(|p| out.extend([p[2], p[1], p[0], 255])),
            Gray8 => self.data.as_chunks::<3>().0.iter().for_each(|p| {
                let (r, g, b) = (p[0] as u32, p[1] as u32, p[2] as u32);
                out.push(((77 * r + 150 * g + 29 * b + 128) >> 8) as u8)
            }),
            Yuy2 | Uyvy => {
                for y in 0..h {
                    for x in (0..w).step_by(2) {
                        let a = self.at(x, y);
                        let b = self.at((x + 1).min(w - 1), y);
                        let u = clamp((cb(a.0, a.1, a.2) + cb(b.0, b.1, b.2) + 1) / 2);
                        let v = clamp((cr(a.0, a.1, a.2) + cr(b.0, b.1, b.2) + 1) / 2);
                        let (ya, yb) = (luma(a.0, a.1, a.2), luma(b.0, b.1, b.2));
                        out.extend(if format == Yuy2 {
                            [ya, u, yb, v]
                        } else {
                            [u, ya, v, yb]
                        });
                    }
                }
            }
            I420 | Nv12 => {
                for y in 0..h {
                    for x in 0..w {
                        let p = self.at(x, y);
                        out.push(luma(p.0, p.1, p.2));
                    }
                }
                let (mut us, mut vs) = (Vec::new(), Vec::new());
                for y in (0..h).step_by(2) {
                    for x in (0..w).step_by(2) {
                        let block = [
                            (x, y),
                            ((x + 1).min(w - 1), y),
                            (x, (y + 1).min(h - 1)),
                            ((x + 1).min(w - 1), (y + 1).min(h - 1)),
                        ];
                        let (mut u, mut v) = (0, 0);
                        for (bx, by) in block {
                            let p = self.at(bx, by);
                            u += cb(p.0, p.1, p.2);
                            v += cr(p.0, p.1, p.2);
                        }
                        us.push(clamp((u + 2) / 4));
                        vs.push(clamp((v + 2) / 4));
                    }
                }
                if format == I420 {
                    out.extend(us);
                    out.extend(vs);
                } else {
                    us.into_iter().zip(vs).for_each(|(u, v)| out.extend([u, v]));
                }
            }
        }
        out
    }
}

/// An encoded image a packet can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Image {
    Jpeg,
    Png,
}

impl Image {
    /// The decoded image, scaled to `size` (bilinear) when it differs.
    pub(crate) fn decode(self, data: &[u8], size: Option<(usize, usize)>) -> Result<Rgb8> {
        let kind = match self {
            Image::Jpeg => image::ImageFormat::Jpeg,
            Image::Png => image::ImageFormat::Png,
        };
        let name = if self == Image::Jpeg { "JPEG" } else { "PNG" };
        let mut rgb = image::load_from_memory_with_format(data, kind)
            .map_err(|e| Error::InvalidPacket(format!("not a {name} image: {e}")))?
            .into_rgb8();
        if let Some((w, h)) = size {
            if (rgb.width() as usize, rgb.height() as usize) != (w, h) {
                rgb = image::imageops::resize(
                    &rgb,
                    w as u32,
                    h as u32,
                    image::imageops::FilterType::Triangle,
                );
            }
        }
        Ok(Rgb8 {
            width: rgb.width() as usize,
            height: rgb.height() as usize,
            data: rgb.into_raw(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Format; 11] = [
        Rgb, Bgr, Rgba, Bgra, Rgbx, Bgrx, Gray8, I420, Nv12, Yuy2, Uyvy,
    ];

    #[test]
    fn names_parse_back() {
        for f in ALL {
            assert_eq!(Format::parse(f.name()), Some(f));
            assert_eq!(Format::parse(&f.name().to_lowercase()), Some(f));
            assert!(INPUTS.contains(f.name()));
            assert_eq!(f.fourcc().is_some(), OUTPUTS.contains(f.name()), "{f:?}");
        }
        assert_eq!(Format::parse("YUYV"), Some(Yuy2));
        assert_eq!(Format::parse("jpeg"), None);
    }

    #[test]
    fn white_black_and_gray_in_every_format() {
        for f in ALL {
            for (w, h) in [(4, 2), (5, 3)] {
                for level in [0u8, 128, 255] {
                    let rgb = Rgb8 {
                        width: w,
                        height: h,
                        data: vec![level; 3 * w * h],
                    };
                    let frame = rgb.to_frame(f);
                    assert_eq!(frame.len(), f.size(w, h), "{f:?} {w}x{h}");
                    let back = Rgb8::from_frame(f, &frame, w, h);
                    assert_eq!(back.data.len(), 3 * w * h);
                    assert!(
                        back.data.iter().all(|&v| v.abs_diff(level) <= 2),
                        "{f:?} {w}x{h} {level}: {:?}",
                        back.data
                    );
                }
            }
        }
    }

    #[test]
    fn yuv_levels_are_bt601_video_range() {
        let white = Rgb8 {
            width: 2,
            height: 2,
            data: vec![255; 12],
        };
        assert_eq!(
            white.to_frame(Yuy2),
            [235, 128, 235, 128, 235, 128, 235, 128]
        );
        assert_eq!(
            Rgb8::black(2, 2).to_frame(Uyvy),
            [128, 16, 128, 16, 128, 16, 128, 16]
        );
        assert_eq!(Rgb8::black(2, 2).to_frame(I420), [16, 16, 16, 16, 128, 128]);
        assert_eq!(Rgb8::black(2, 2).to_frame(Gray8), [0; 4]);
        // Red keeps its hue: Cr high, Cb low.
        let red = Rgb8 {
            width: 2,
            height: 1,
            data: vec![255, 0, 0, 255, 0, 0],
        };
        let f = red.to_frame(Nv12);
        assert_eq!(f[..2], [82, 82]);
        assert!(f[2] < 128 && f[3] > 200, "{f:?}");
    }

    #[test]
    fn colors_survive_a_round_trip() {
        let (w, h) = (6, 4);
        let data: Vec<u8> = (0..3 * w * h).map(|i| (i * 37 % 256) as u8).collect();
        let rgb = Rgb8 {
            width: w,
            height: h,
            data: data.clone(),
        };
        for f in [Rgb, Bgr, Rgba, Bgra, Rgbx, Bgrx] {
            assert_eq!(
                Rgb8::from_frame(f, &rgb.to_frame(f), w, h).data,
                data,
                "{f:?}"
            );
        }
        // BGRA is CARLA's camera image: bytes B, G, R, A.
        let bgra = Rgb8::from_frame(Bgra, &[1, 2, 3, 255], 1, 1);
        assert_eq!(bgra.data, [3, 2, 1]);
    }

    #[test]
    fn packed_and_gstreamer_layouts() {
        // RGB 5x2: GStreamer pads the 15-byte rows to 16.
        let padded: Vec<u8> = (0..32).collect();
        let packed = Rgb.packed(&padded, 5, 2).unwrap();
        assert_eq!(&packed[..15], &padded[..15]);
        assert_eq!(&packed[15..], &padded[16..31]);
        let err = Rgb.packed(&[0; 7], 5, 2).unwrap_err().to_string();
        assert!(err.contains("30 (or 32)"), "{err}");
        // 6x4 I420 and NV12: rows padded to 8 bytes, 36 packed, 48 padded.
        for f in [I420, Nv12] {
            assert_eq!(f.size(6, 4), 36);
            assert_eq!(f.packed(&[0; 48], 6, 4).unwrap().len(), 36);
            let err = f.packed(&[0; 35], 6, 4).unwrap_err().to_string();
            assert!(err.contains("36 (or 48)"), "{err}");
        }
        // Already aligned: one size only.
        let err = Rgba.packed(&[0; 3], 2, 2).unwrap_err().to_string();
        assert!(err.contains("is 16, not 3"), "{err}");
        assert!(matches!(
            Rgba.packed(&[0; 16], 2, 2).unwrap(),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn images_decode_and_scale() {
        let mut png = Vec::new();
        image::RgbImage::from_pixel(8, 4, image::Rgb([255, 0, 0]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let rgb = Image::Png.decode(&png, None).unwrap();
        assert_eq!((rgb.width, rgb.height), (8, 4));
        assert!(rgb.data.chunks(3).all(|p| p == [255, 0, 0]));
        let small = Image::Png.decode(&png, Some((4, 2))).unwrap();
        assert_eq!((small.width, small.height, small.data.len()), (4, 2, 24));

        let mut jpeg = Vec::new();
        image::RgbImage::from_pixel(16, 8, image::Rgb([255, 255, 255]))
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let rgb = Image::Jpeg.decode(&jpeg, Some((32, 16))).unwrap();
        assert_eq!((rgb.width, rgb.height), (32, 16));
        assert!(rgb.data.iter().all(|&v| v >= 250));

        let err = Image::Png
            .decode(b"not a png", None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a PNG image"), "{err}");
        assert!(Image::Jpeg.decode(&png, None).is_err());
    }
}
