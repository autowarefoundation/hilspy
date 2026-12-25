//! `v4l2://DEVICE`: video frames into a V4L2 output device (Linux), such as
//! a `v4l2loopback` camera. The frames are converted in Rust and queued
//! through memory-mapped buffers, so it needs no library on the host.
//!
//! Every sent packet is one frame. `v4l2:///dev/video10?width=640&height=480`.
//! Options:
//!
//! * `format`: what a packet holds, a raw video format (`RGB`, the default,
//!   `BGR`, `RGBA`, `BGRA`, `RGBx`, `BGRx`, `GRAY8`, `I420`, `NV12`, `YUY2`,
//!   `UYVY`) or an encoded image, `jpeg` or `png`;
//! * `width`, `height`: the frame size, required for raw formats; for
//!   `jpeg` / `png` the size to scale to (default: the first image's);
//! * `fps`: the nominal frame rate given to the device (`30`, the default,
//!   or `30000/1001`); frames go out as they are sent, the caller paces them;
//! * `output`: the format the device receives (default `YUY2`, which
//!   browsers, OpenCV and ROS camera drivers read; also `UYVY`, `RGB`, `BGR`,
//!   `GRAY8`, `I420`, `NV12`).
//!
//! YUV is BT.601 in the video range, and `GRAY8` is full-range luma. A raw
//! frame is either tightly packed (rows unpadded, planes back to back, as
//! `numpy.ndarray.tobytes()` gives) or laid out with GStreamer's default
//! strides and plane offsets. A frame of another size, or an image that does
//! not decode, fails its send only. It receives nothing.
//!
//! Opening the device sets its format and writes a black frame. A
//! v4l2loopback device is a camera to its clients only from its first frame
//! on, so a client that starts before the first send (a camera driver
//! launched ahead of a simulation) still finds a camera. An image format
//! without `width` and `height` sets the device to the first image's size,
//! when it is sent.

mod device;
mod frame;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use self::frame::{Format, Image, Rgb8, INPUTS, OUTPUTS};
use super::Transport;
use crate::error::{Error, Result};
use crate::message::Packet;
use crate::queue::Queue;
use crate::url::Endpoint;
use crate::value::Options;

/// Where converted frames go: the device, or a list in tests.
trait Sink: Send {
    fn write(&mut self, frame: &[u8]) -> Result<()>;
}

impl Sink for device::Device {
    fn write(&mut self, frame: &[u8]) -> Result<()> {
        device::Device::write(self, frame)
    }
}

/// Opens the sink for frames of a size.
type Opener = Box<dyn Fn(usize, usize) -> Result<Box<dyn Sink>> + Send + Sync>;

/// What a packet holds.
enum Input {
    Raw(Format),
    Image(Image),
}

struct State {
    sink: Option<Box<dyn Sink>>,
    /// The frame size, once known.
    size: Option<(usize, usize)>,
}

pub(crate) struct V4l2 {
    input: Input,
    output: Format,
    open: Opener,
    state: Mutex<State>,
    closed: AtomicBool,
    /// Never filled: `recv` waits on it until the timeout or `close`.
    idle: Queue,
}

fn take_size(o: &mut Options, key: &str) -> Result<Option<usize>> {
    o.take_str(key)?
        .map(|v| {
            v.parse::<u32>()
                .ok()
                .filter(|n| (1..=16384).contains(n))
                .map(|n| n as usize)
                .ok_or_else(|| Error::Config(format!("v4l2 option {key}: {v:?} is not a size")))
        })
        .transpose()
}

fn fraction(v: &str) -> Option<(u32, u32)> {
    let (n, d) = v.split_once('/').unwrap_or((v, "1"));
    let (n, d) = (n.parse::<u32>().ok()?, d.parse::<u32>().ok()?);
    (n > 0 && d > 0).then_some((n, d))
}

impl V4l2 {
    pub(crate) fn open(endpoint: Endpoint) -> Result<Self> {
        if endpoint.address.is_empty() {
            return Err(Error::Config(
                "v4l2:// needs a device: v4l2:///dev/video10".into(),
            ));
        }
        let path = endpoint.address;
        Self::with_opener(endpoint.options, move |output, fps| {
            Box::new(move |w, h| {
                Ok(Box::new(device::Device::open(&path, output, w, h, fps)?) as Box<dyn Sink>)
            })
        })
    }

    /// The transport into the sinks that `opener(output, fps)` opens; the
    /// device's, once the size is known (at once for a raw format), gets a
    /// black frame first.
    fn with_opener(
        mut o: Options,
        opener: impl FnOnce(Format, (u32, u32)) -> Opener,
    ) -> Result<Self> {
        let format = o.take_str("format")?.unwrap_or_else(|| "RGB".into());
        let width = take_size(&mut o, "width")?;
        let height = take_size(&mut o, "height")?;
        let fps = match o.take_str("fps")? {
            None => (30, 1),
            Some(v) => fraction(&v).ok_or_else(|| {
                Error::Config(format!(
                    "v4l2 option fps: {v:?} is not a rate (30, 30000/1001)"
                ))
            })?,
        };
        let output = o.take_str("output")?.unwrap_or_else(|| "YUY2".into());
        let output = Format::parse(&output)
            .filter(|f| f.fourcc().is_some())
            .ok_or_else(|| {
                Error::Config(format!(
                    "v4l2 option output: {output:?} is not a format a device receives ({OUTPUTS})"
                ))
            })?;
        o.finish("v4l2://")?;

        let input = match format.to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Input::Image(Image::Jpeg),
            "png" => Input::Image(Image::Png),
            _ => Input::Raw(Format::parse(&format).ok_or_else(|| {
                Error::Config(format!(
                    "v4l2 option format: {format:?} is not a video format ({INPUTS}, jpeg, png)"
                ))
            })?),
        };
        let size = match (width, height) {
            (Some(w), Some(h)) => Some((w, h)),
            (None, None) if matches!(input, Input::Image(_)) => None,
            _ => {
                return Err(Error::Config(format!(
                    "v4l2:// format {format} needs width and height"
                )))
            }
        };
        let this = Self {
            input,
            output,
            open: opener(output, fps),
            state: Mutex::new(State { sink: None, size }),
            closed: AtomicBool::new(false),
            idle: Queue::default(),
        };
        if let Some((w, h)) = size {
            let mut state = this.state.lock().unwrap();
            this.start(&mut state, w, h)?;
        }
        Ok(this)
    }

    /// Opens the sink for `w` x `h` frames and writes a black one.
    fn start(&self, state: &mut State, w: usize, h: usize) -> Result<()> {
        let mut sink = (self.open)(w, h)?;
        sink.write(&Rgb8::black(w, h).to_frame(self.output))?;
        state.size = Some((w, h));
        state.sink = Some(sink);
        Ok(())
    }

    /// A packet as a frame of the output format.
    fn convert(
        &self,
        data: &[u8],
        size: Option<(usize, usize)>,
    ) -> Result<(Vec<u8>, usize, usize)> {
        let rgb = match self.input {
            Input::Raw(format) => {
                let (w, h) = size.expect("a raw format has a size");
                let data = format.packed(data, w, h)?;
                if format == self.output {
                    return Ok((data.into_owned(), w, h));
                }
                Rgb8::from_frame(format, &data, w, h)
            }
            Input::Image(image) => image.decode(data, size)?,
        };
        Ok((rgb.to_frame(self.output), rgb.width, rgb.height))
    }
}

impl Transport for V4l2 {
    fn send(&self, packet: &Packet) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let size = self.state.lock().unwrap().size;
        let (frame, w, h) = self.convert(&packet.data, size)?;
        let mut state = self.state.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        if state.sink.is_none() {
            self.start(&mut state, w, h)?;
        }
        state.sink.as_mut().expect("started").write(&frame)
    }

    /// A V4L2 output receives nothing: wait out the timeout.
    fn recv(&self, timeout: Option<Duration>) -> Result<Option<Packet>> {
        self.idle.pop(timeout)
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.state.lock().unwrap().sink = None;
        }
        self.idle.close();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn options(query: &str) -> Options {
        Endpoint::parse(&format!("v4l2:///dev/null?{query}"))
            .unwrap()
            .options
    }

    /// The frames a test sink received, with the size each sink was opened
    /// for.
    #[derive(Clone, Default)]
    struct Frames(Arc<Mutex<Vec<Written>>>);

    /// The size of the sink, and the frame.
    type Written = ((usize, usize), Vec<u8>);

    struct ListSink {
        size: (usize, usize),
        frames: Frames,
    }

    impl Sink for ListSink {
        fn write(&mut self, frame: &[u8]) -> Result<()> {
            self.frames
                .0
                .lock()
                .unwrap()
                .push((self.size, frame.to_vec()));
            Ok(())
        }
    }

    impl Frames {
        fn take(&self) -> Vec<Written> {
            std::mem::take(&mut self.0.lock().unwrap())
        }
    }

    fn open(query: &str) -> (V4l2, Frames) {
        let frames = Frames::default();
        let list = frames.clone();
        let t = V4l2::with_opener(options(query), move |_, _| {
            Box::new(move |w, h| {
                Ok(Box::new(ListSink {
                    size: (w, h),
                    frames: list.clone(),
                }) as Box<dyn Sink>)
            })
        })
        .unwrap();
        (t, frames)
    }

    #[test]
    fn opening_writes_a_black_frame() {
        // RGB in, YUY2 out: black is luma 16, chroma 128.
        let (t, frames) = open("width=6&height=2");
        let got = frames.take();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, (6, 2));
        assert_eq!(got[0].1, [16, 128, 16, 128].repeat(6));
        // Then the frames sent: white is luma 235.
        t.send(&Packet::bytes(vec![255u8; 6 * 2 * 3])).unwrap();
        assert_eq!(frames.take()[0].1, [235, 128, 235, 128].repeat(6));
        // An image format of a given size, too.
        let (_t, frames) = open("format=jpeg&width=16&height=8&output=GRAY8");
        assert_eq!(frames.take(), [((16, 8), vec![0u8; 128])]);
    }

    #[test]
    fn an_image_of_no_size_sets_the_first_images() {
        let (t, frames) = open("format=png&output=RGB");
        assert!(frames.take().is_empty());
        let png = |w, h, c| {
            let mut out = Vec::new();
            image::RgbImage::from_pixel(w, h, image::Rgb(c))
                .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        t.send(&Packet::bytes(png(4, 2, [10, 20, 30]))).unwrap();
        let got = frames.take();
        assert_eq!(got.len(), 2, "a black frame, then the image");
        assert_eq!(got[0], ((4, 2), vec![0; 24]));
        assert_eq!(got[1].1, [10, 20, 30].repeat(8));
        // Later images are scaled to that size.
        t.send(&Packet::bytes(png(8, 4, [10, 20, 30]))).unwrap();
        assert_eq!(frames.take()[0].1.len(), 24);
        // A broken one fails its own send only.
        let err = t.send(&Packet::bytes(b"not a png".to_vec())).unwrap_err();
        assert!(matches!(err, Error::InvalidPacket(_)), "{err}");
        t.send(&Packet::bytes(png(4, 2, [0, 0, 0]))).unwrap();
        assert_eq!(frames.take().len(), 1);
    }

    #[test]
    fn same_format_passes_unchanged() {
        let (t, frames) = open("format=GRAY8&output=GRAY8&width=8&height=4");
        frames.take();
        let frame: Vec<u8> = (0..32).collect();
        t.send(&Packet::bytes(frame.clone())).unwrap();
        assert_eq!(frames.take()[0].1, frame);
        t.close();
        assert!(matches!(t.send(&Packet::bytes(frame)), Err(Error::Closed)));
    }

    #[test]
    fn padded_and_wrong_sizes() {
        // 5 pixels wide: GStreamer pads RGB rows to 16 bytes, numpy does not.
        let (t, frames) = open("width=5&height=2&output=RGB&fps=30000/1001");
        frames.take();
        let mut padded = vec![7u8; 32];
        padded[15] = 0;
        padded[31] = 0;
        t.send(&Packet::bytes(padded)).unwrap();
        assert_eq!(frames.take()[0].1, vec![7u8; 30]);
        let err = t
            .send(&Packet::bytes(vec![0u8; 7]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("30 (or 32)"), "{err}");
        // Still open after it.
        t.send(&Packet::bytes(vec![0u8; 30])).unwrap();
    }

    #[test]
    fn carla_bgra_becomes_yuy2() {
        let (t, frames) = open("format=BGRA&width=2&height=1");
        frames.take();
        // Blue, as CARLA's BGRA bytes.
        t.send(&Packet::bytes(vec![255, 0, 0, 255, 255, 0, 0, 255]))
            .unwrap();
        let f = &frames.take()[0].1;
        assert_eq!((f[0], f[2]), (41, 41));
        assert!(f[1] > 200 && f[3] < 128, "{f:?}");
    }

    #[test]
    fn receives_nothing() {
        let (t, _frames) = open("format=GRAY8&width=2&height=2");
        assert!(t.recv(Some(Duration::from_millis(20))).unwrap().is_none());
        std::thread::scope(|s| {
            let r = s.spawn(|| t.recv(None));
            std::thread::sleep(Duration::from_millis(20));
            t.close();
            assert!(matches!(r.join().unwrap(), Err(Error::Closed)));
        });
    }

    #[test]
    fn bad_options() {
        let err = |url: &str| {
            V4l2::open(Endpoint::parse(url).unwrap())
                .err()
                .unwrap()
                .to_string()
        };
        assert!(err("v4l2://?width=2&height=2").contains("needs a device"));
        assert!(err("v4l2:///dev/video99?format=RGB").contains("needs width and height"));
        assert!(err("v4l2:///dev/video99?format=jpeg&width=2").contains("needs width and height"));
        assert!(err("v4l2:///dev/video99?format=XYZ&width=2&height=2").contains("format"));
        assert!(err("v4l2:///dev/video99?output=jpeg").contains("output"));
        assert!(err("v4l2:///dev/video99?output=BGRA&width=2&height=2").contains("output"));
        assert!(err("v4l2:///dev/video99?width=0&height=2").contains("width"));
        assert!(err("v4l2:///dev/video99?fps=fast&width=2&height=2").contains("fps"));
        assert!(err("v4l2:///dev/video99?typo&width=2&height=2").contains("typo"));
        // A device that is not there fails at open.
        let e = err("v4l2:///nonexistent/video0?width=2&height=2");
        assert!(e.contains("nonexistent"), "{e}");
    }
}
