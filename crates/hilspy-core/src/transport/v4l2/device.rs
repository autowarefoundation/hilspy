//! A V4L2 output device (a v4l2loopback camera), fed with memory-mapped
//! streaming I/O as GStreamer's `v4l2sink` does: `VIDIOC_S_FMT` sets the
//! format, and every frame is copied into a mapped buffer and queued.
//!
//! Not `write()`: v4l2loopback 0.12 (the module of Ubuntu 22.04 and 24.04)
//! does not make a device an output again after a `write()` writer closes
//! it, until the module is reloaded.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;

use super::frame::Format;
use crate::error::{Error, Result};

const VIDEO_OUTPUT: u32 = 2; // V4L2_BUF_TYPE_VIDEO_OUTPUT
const MEMORY_MMAP: u32 = 1;
const FIELD_NONE: u32 = 1;
const CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const CAP_VIDEO_OUTPUT: u32 = 0x0000_0002;
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const CAP_TIMEPERFRAME: u32 = 0x1000;
const COLORSPACE_SMPTE170M: u32 = 1; // BT.601
const COLORSPACE_SRGB: u32 = 8;
const QUANTIZATION_FULL: u32 = 1;
const QUANTIZATION_LIMITED: u32 = 2;
/// Buffers to ask for: one being shown, one being filled.
const BUFFERS: u32 = 2;

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    private: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

/// `struct v4l2_format`'s union: 200 bytes, aligned as a pointer (one of
/// its members holds pointers), so its offset and the struct's size follow
/// the architecture as the kernel's do.
#[repr(C)]
union FormatUnion {
    pix: PixFormat,
    raw: [u8; 200],
    _align: *mut libc::c_void,
}

#[repr(C)]
struct V4l2Format {
    kind: u32,
    fmt: FormatUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OutputParm {
    capability: u32,
    outputmode: u32,
    numerator: u32,
    denominator: u32,
    extendedmode: u32,
    writebuffers: u32,
    reserved: [u32; 4],
}

#[repr(C)]
union ParmUnion {
    output: OutputParm,
    raw: [u8; 200],
}

#[repr(C)]
struct StreamParm {
    kind: u32,
    parm: ParmUnion,
}

#[repr(C)]
struct RequestBuffers {
    count: u32,
    kind: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Timecode {
    kind: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
union BufferMemory {
    offset: u32,
    userptr: libc::c_ulong,
    planes: *mut libc::c_void,
    fd: i32,
}

/// `struct v4l2_buffer`, with the architecture's `timeval`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Buffer {
    index: u32,
    kind: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: Timecode,
    sequence: u32,
    memory: u32,
    m: BufferMemory,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

/// `_IOR` / `_IOW` / `_IOWR` of the `'V'` ioctls.
const fn ioc(dir: u64, nr: u64, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((b'V' as u64) << 8) | nr
}
const WRITE: u64 = 1;
const READ: u64 = 2;
const READ_WRITE: u64 = 3;
const VIDIOC_QUERYCAP: u64 = ioc(READ, 0, std::mem::size_of::<Capability>());
const VIDIOC_S_FMT: u64 = ioc(READ_WRITE, 5, std::mem::size_of::<V4l2Format>());
const VIDIOC_REQBUFS: u64 = ioc(READ_WRITE, 8, std::mem::size_of::<RequestBuffers>());
const VIDIOC_QUERYBUF: u64 = ioc(READ_WRITE, 9, std::mem::size_of::<Buffer>());
const VIDIOC_QBUF: u64 = ioc(READ_WRITE, 15, std::mem::size_of::<Buffer>());
const VIDIOC_DQBUF: u64 = ioc(READ_WRITE, 17, std::mem::size_of::<Buffer>());
const VIDIOC_STREAMON: u64 = ioc(WRITE, 18, std::mem::size_of::<libc::c_int>());
const VIDIOC_STREAMOFF: u64 = ioc(WRITE, 19, std::mem::size_of::<libc::c_int>());
const VIDIOC_S_PARM: u64 = ioc(READ_WRITE, 22, std::mem::size_of::<StreamParm>());

fn ioctl<T>(file: &File, request: u64, arg: &mut T) -> std::io::Result<()> {
    loop {
        // SAFETY: `arg` is the `#[repr(C)]` struct of `request`, whose
        // size is encoded in `request`; the kernel reads and writes only
        // that much.
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), request as _, arg as *mut T) };
        if rc >= 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn fourcc_name(code: u32) -> String {
    code.to_le_bytes().iter().map(|&b| b as char).collect()
}

/// A buffer of the device mapped into this process.
struct Mapped {
    ptr: *mut u8,
    len: usize,
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: mapped by `Device::open` with this length, unmapped once.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

pub(crate) struct Device {
    file: File,
    buffers: Vec<Mapped>,
    /// Buffers not queued: each is filled and queued once at the start.
    fresh: Vec<u32>,
    streaming: bool,
    /// Bytes per row of the first plane, as the device lays frames out.
    bytesperline: usize,
    sizeimage: usize,
    format: Format,
    width: usize,
    height: usize,
}

// SAFETY: the mappings are owned by the device and used only through
// `&mut self`.
unsafe impl Send for Device {}

fn zeroed_buffer(index: u32) -> Buffer {
    // SAFETY: integers, a timeval and a union of integers / a pointer:
    // all zero is valid.
    let mut b: Buffer = unsafe { std::mem::zeroed() };
    b.index = index;
    b.kind = VIDEO_OUTPUT;
    b.memory = MEMORY_MMAP;
    b
}

impl Device {
    /// `path` opened as an output of `format` frames of `width` x `height`,
    /// at `fps` (numerator, denominator) where the device takes a rate.
    pub(crate) fn open(
        path: &str,
        format: Format,
        width: usize,
        height: usize,
        fps: (u32, u32),
    ) -> Result<Self> {
        let pixelformat = format.fourcc().expect("an output format");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| Error::Config(format!("v4l2: cannot open {path}: {e}")))?;
        // SAFETY: plain integers and byte arrays, all zero is valid.
        let mut cap: Capability = unsafe { std::mem::zeroed() };
        ioctl(&file, VIDIOC_QUERYCAP, &mut cap)
            .map_err(|e| Error::Config(format!("v4l2: {path} is not a V4L2 device: {e}")))?;
        let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 {
            cap.device_caps
        } else {
            cap.capabilities
        };
        if caps & CAP_VIDEO_OUTPUT == 0 {
            return Err(Error::Config(if caps & CAP_VIDEO_CAPTURE != 0 {
                format!(
                    "v4l2: {path} is a camera, not a video output (a v4l2loopback device \
                     with exclusive_caps is a camera while another program feeds it)"
                )
            } else {
                format!("v4l2: {path} is not a video output device")
            }));
        }

        let (colorspace, quantization) = if format.is_yuv() {
            (COLORSPACE_SMPTE170M, QUANTIZATION_LIMITED)
        } else {
            (COLORSPACE_SRGB, QUANTIZATION_FULL)
        };
        let mut fmt = V4l2Format {
            kind: VIDEO_OUTPUT,
            fmt: FormatUnion { raw: [0; 200] },
        };
        fmt.fmt.pix = PixFormat {
            width: width as u32,
            height: height as u32,
            pixelformat,
            field: FIELD_NONE,
            bytesperline: 0,
            sizeimage: 0,
            colorspace,
            private: 0,
            flags: 0,
            ycbcr_enc: 0,
            quantization,
            xfer_func: 0,
        };
        let wanted = format!("{width}x{height} {}", format.name());
        ioctl(&file, VIDIOC_S_FMT, &mut fmt)
            .map_err(|e| Error::Config(format!("v4l2: {path} refuses {wanted} frames: {e}")))?;
        // SAFETY: VIDIOC_S_FMT filled the `pix` member it was given.
        let pix = unsafe { fmt.fmt.pix };
        if (pix.width as usize, pix.height as usize, pix.pixelformat)
            != (width, height, pixelformat)
        {
            return Err(Error::Config(format!(
                "v4l2: {path} takes {}x{} {} frames, not {wanted}",
                pix.width,
                pix.height,
                fourcc_name(pix.pixelformat)
            )));
        }

        // The rate is a hint to the device's clients; a device without one
        // still takes frames as they come.
        let mut parm = StreamParm {
            kind: VIDEO_OUTPUT,
            parm: ParmUnion { raw: [0; 200] },
        };
        parm.parm.output = OutputParm {
            capability: CAP_TIMEPERFRAME,
            outputmode: 0,
            // A rate of n/d frames a second is d/n seconds a frame.
            numerator: fps.1,
            denominator: fps.0,
            extendedmode: 0,
            writebuffers: 0,
            reserved: [0; 4],
        };
        let _ = ioctl(&file, VIDIOC_S_PARM, &mut parm);

        let mut req = RequestBuffers {
            count: BUFFERS,
            kind: VIDEO_OUTPUT,
            memory: MEMORY_MMAP,
            capabilities: 0,
            flags: 0,
            reserved: [0; 3],
        };
        ioctl(&file, VIDIOC_REQBUFS, &mut req).map_err(|e| {
            Error::Config(format!("v4l2: {path} gives no memory-mapped buffers: {e}"))
        })?;
        if req.count == 0 {
            return Err(Error::Config(format!(
                "v4l2: {path} gives no memory-mapped buffers"
            )));
        }
        let mut buffers = Vec::with_capacity(req.count as usize);
        for index in 0..req.count {
            let mut b = zeroed_buffer(index);
            ioctl(&file, VIDIOC_QUERYBUF, &mut b)
                .map_err(|e| Error::Config(format!("v4l2: {path}, buffer {index}: {e}")))?;
            // SAFETY: the kernel gave this offset and length for a shared
            // mapping of the device; it stays mapped until `Mapped` drops.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    b.length as usize,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    b.m.offset as libc::off_t,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(Error::Config(format!(
                    "v4l2: {path}, buffer {index}: {}",
                    std::io::Error::last_os_error()
                )));
            }
            buffers.push(Mapped {
                ptr: ptr.cast(),
                len: b.length as usize,
            });
        }

        let packed_row = format.planes(width, 1)[0].0;
        Ok(Self {
            file,
            fresh: (0..req.count).rev().collect(),
            buffers,
            streaming: false,
            bytesperline: (pix.bytesperline as usize).max(packed_row),
            sizeimage: (pix.sizeimage as usize).max(format.size(width, height)),
            format,
            width,
            height,
        })
    }

    /// Queues one tightly packed frame, in the device's row layout.
    pub(crate) fn write(&mut self, frame: &[u8]) -> Result<()> {
        let index = match self.fresh.pop() {
            Some(i) => i,
            None => {
                // The output gives a queued buffer back once it is shown.
                let mut b = zeroed_buffer(0);
                ioctl(&self.file, VIDIOC_DQBUF, &mut b).map_err(Error::Io)?;
                b.index
            }
        };
        let buffer = &self.buffers[index as usize];
        // SAFETY: the mapping is `len` bytes, writable, and not queued.
        let out = unsafe { std::slice::from_raw_parts_mut(buffer.ptr, buffer.len) };
        let used = self.sizeimage.min(out.len());
        self.lay_out(frame, &mut out[..used]);

        let mut b = zeroed_buffer(index);
        b.bytesused = used as u32;
        b.field = FIELD_NONE;
        ioctl(&self.file, VIDIOC_QBUF, &mut b).map_err(Error::Io)?;
        if !self.streaming {
            let mut kind = VIDEO_OUTPUT as libc::c_int;
            ioctl(&self.file, VIDIOC_STREAMON, &mut kind).map_err(Error::Io)?;
            self.streaming = true;
        }
        Ok(())
    }

    /// `frame`'s planes at the device's strides in `out`.
    fn lay_out(&self, frame: &[u8], out: &mut [u8]) {
        let planes = self.format.planes(self.width, self.height);
        if self.bytesperline == planes[0].0 {
            let n = frame.len().min(out.len());
            out[..n].copy_from_slice(&frame[..n]);
            return;
        }
        // V4L2's planar layouts: the chroma rows of I420 are half the luma
        // stride, those of NV12 the whole.
        let chroma = if self.format == Format::I420 {
            self.bytesperline / 2
        } else {
            self.bytesperline
        };
        let (mut src, mut at) = (frame, 0);
        for ((row, rows), stride) in planes.into_iter().zip([self.bytesperline, chroma, chroma]) {
            for r in 0..rows {
                let dst = at + r * stride;
                if dst + row <= out.len() {
                    out[dst..dst + row].copy_from_slice(&src[..row]);
                }
                src = &src[row..];
            }
            at += rows * stride;
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if self.streaming {
            let mut kind = VIDEO_OUTPUT as libc::c_int;
            let _ = ioctl(&self.file, VIDIOC_STREAMOFF, &mut kind);
        }
        // Unmapped before the file closes.
        self.buffers.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600);
        assert_eq!(VIDIOC_S_PARM, 0xc0cc_5616);
        assert_eq!(VIDIOC_REQBUFS, 0xc014_5608);
        assert_eq!(VIDIOC_STREAMON, 0x4004_5612);
        assert_eq!(VIDIOC_STREAMOFF, 0x4004_5613);
        if cfg!(target_pointer_width = "64") {
            assert_eq!(VIDIOC_S_FMT, 0xc0d0_5605);
            assert_eq!(VIDIOC_QUERYBUF, 0xc058_5609);
            assert_eq!(VIDIOC_QBUF, 0xc058_560f);
            assert_eq!(VIDIOC_DQBUF, 0xc058_5611);
        }
        assert_eq!(fourcc_name(Format::Yuy2.fourcc().unwrap()), "YUYV");
    }

    #[test]
    fn a_file_that_is_no_device_is_refused() {
        let err = Device::open("/dev/null", Format::Yuy2, 2, 2, (30, 1))
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("/dev/null is not a V4L2 device"), "{err}");
        let err = Device::open("/nonexistent/video0", Format::Yuy2, 2, 2, (30, 1))
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("cannot open /nonexistent/video0"), "{err}");
    }
}
