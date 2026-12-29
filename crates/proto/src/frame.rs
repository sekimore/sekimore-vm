//! The cable's framing: each Ethernet frame is a 4-byte big-endian length, then the frame (qemu's
//! "stream" netdev format). A stream carries frames back to back; one read is not one frame.
//!
//! A length of 0 is a keepalive ([`KEEPALIVE`]): no frame follows, and nobody forwards it. The relay
//! sends one to each end every second and the guest's forwarder sends one after a quiet second, so
//! either side can tell a dead stream from a quiet wire (spike/win-cable's `frame.go`). Readers
//! return it as an empty frame.
//!
//! Any other length outside [`MIN_FRAME`]..=[`MAX_FRAME`] means the peer is broken or hostile. The
//! stream cannot be resynchronised, so the reader must close the connection.

use std::fmt;
use std::io::{self, Read, Write};

pub const HDR_LEN: usize = 4;
/// An Ethernet header with no payload.
pub const MIN_FRAME: usize = 14;
/// A TAP device with MTU 65521 (65535 minus the 14-byte header).
pub const MAX_FRAME: usize = 65535;
/// A keepalive record: a header with length 0 and no frame.
pub const KEEPALIVE: [u8; HDR_LEN] = [0; HDR_LEN];

/// Whether a length is refused: anything outside the frame bounds but a keepalive's 0.
fn bad_len(n: u32) -> bool {
    n != 0 && ((n as usize) < MIN_FRAME || n as usize > MAX_FRAME)
}

#[derive(Debug)]
pub enum FrameError {
    /// The length field is outside [`MIN_FRAME`]..=[`MAX_FRAME`] and not a keepalive's 0.
    Length(u32),
    Io(io::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Length(n) => {
                write!(
                    f,
                    "frame length {n} outside [{MIN_FRAME}, {MAX_FRAME}] (0: a keepalive)"
                )
            }
            FrameError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        FrameError::Io(e)
    }
}

/// Reads one frame into `buf` and returns the frame without its header; a keepalive is an empty
/// frame. `Ok(None)` is a clean end of stream before a header; an end inside a frame is
/// `UnexpectedEof`.
pub fn read_frame<'a, R: Read>(
    r: &mut R,
    buf: &'a mut [u8; MAX_FRAME],
) -> Result<Option<&'a [u8]>, FrameError> {
    let mut h = [0u8; HDR_LEN];
    let mut got = 0;
    while got < HDR_LEN {
        match r.read(&mut h[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let n = u32::from_be_bytes(h);
    if bad_len(n) {
        return Err(FrameError::Length(n));
    }
    let f = &mut buf[..n as usize];
    r.read_exact(f)?;
    Ok(Some(f))
}

/// Writes one frame with its header. Refuses a frame the reader would refuse, and an empty one
/// (write [`KEEPALIVE`] for a keepalive).
pub fn write_frame<W: Write>(w: &mut W, frame: &[u8]) -> Result<(), FrameError> {
    if frame.len() < MIN_FRAME || frame.len() > MAX_FRAME {
        return Err(FrameError::Length(frame.len() as u32));
    }
    let mut out = Vec::with_capacity(HDR_LEN + frame.len());
    append_frame(&mut out, frame);
    w.write_all(&out)?;
    Ok(())
}

/// Appends header and frame to `dst` (a batch of frames written at once).
pub fn append_frame(dst: &mut Vec<u8>, frame: &[u8]) {
    dst.extend_from_slice(&(frame.len() as u32).to_be_bytes());
    dst.extend_from_slice(frame);
}

/// A resumable frame reader for a stream with read timeouts: [`Decoder::fill`] takes whatever one
/// read returns, [`Decoder::next_frame`] hands out whole frames. A timeout between two reads loses
/// nothing, which [`read_frame`] cannot promise.
pub struct Decoder {
    buf: Box<[u8]>,
    start: usize,
    end: usize,
}

impl Decoder {
    /// A decoder whose buffer holds `cap` bytes, at least one largest frame with its header.
    pub fn new(cap: usize) -> Decoder {
        Decoder {
            buf: vec![0u8; cap.max(HDR_LEN + MAX_FRAME)].into_boxed_slice(),
            start: 0,
            end: 0,
        }
    }

    /// One read from `r` into the buffer. `Ok(0)` is the end of the stream.
    pub fn fill<R: Read>(&mut self, r: &mut R) -> io::Result<usize> {
        // keep room for a whole frame after what is buffered
        if self.start > 0 && self.buf.len() - self.end < HDR_LEN + MAX_FRAME {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
        }
        let n = r.read(&mut self.buf[self.end..])?;
        self.end += n;
        Ok(n)
    }

    /// The next whole frame without its header (empty: a keepalive), `Ok(None)` when it has not
    /// all arrived yet. A length outside the bounds is refused as soon as its header is in.
    pub fn next_frame(&mut self) -> Result<Option<&[u8]>, FrameError> {
        let avail = self.end - self.start;
        if avail < HDR_LEN {
            return Ok(None);
        }
        let h: [u8; HDR_LEN] = self.buf[self.start..self.start + HDR_LEN]
            .try_into()
            .expect("four bytes");
        let n = u32::from_be_bytes(h);
        if bad_len(n) {
            return Err(FrameError::Length(n));
        }
        let n = n as usize;
        if avail < HDR_LEN + n {
            return Ok(None);
        }
        let from = self.start + HDR_LEN;
        self.start = from + n;
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
        }
        Ok(Some(&self.buf[from..from + n]))
    }

    /// Bytes of a frame that has not all arrived. Non-zero at the end of the stream: it ended
    /// inside a frame.
    pub fn buffered(&self) -> usize {
        self.end - self.start
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A reader that returns at most `step` bytes per read, as a stream socket may.
    struct Chop<R> {
        r: R,
        step: usize,
    }

    impl<R: Read> Read for Chop<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.step);
            self.r.read(&mut buf[..n])
        }
    }

    fn frame(n: usize, fill: u8) -> Vec<u8> {
        vec![fill; n]
    }

    #[test]
    fn frames_round_trip_back_to_back_and_split_at_any_offset() {
        let frames = [frame(MIN_FRAME, 1), frame(1500, 2), frame(MAX_FRAME, 3)];
        let mut s = Vec::new();
        for f in &frames {
            append_frame(&mut s, f);
        }
        for step in [1, 3, 4, 5, 7, 1500, 1 << 20] {
            let mut r = Chop {
                r: Cursor::new(&s),
                step,
            };
            let mut buf = Box::new([0u8; MAX_FRAME]);
            for f in &frames {
                let got = read_frame(&mut r, &mut buf).unwrap().unwrap();
                assert_eq!(got, &f[..], "step {step}");
            }
            assert!(read_frame(&mut r, &mut buf).unwrap().is_none());
        }
    }

    #[test]
    fn lengths_outside_the_bounds_are_refused() {
        let mut buf = Box::new([0u8; MAX_FRAME]);
        for n in [1u32, 13, 65536, u32::MAX] {
            let mut s = n.to_be_bytes().to_vec();
            s.extend(vec![0u8; 64]);
            match read_frame(&mut Cursor::new(s), &mut buf) {
                Err(FrameError::Length(x)) => assert_eq!(x, n),
                other => panic!("{n}: {other:?}"),
            }
        }
        for n in [14u32, 65535] {
            let mut s = n.to_be_bytes().to_vec();
            s.extend(vec![0u8; n as usize]);
            assert!(read_frame(&mut Cursor::new(s), &mut buf).unwrap().is_some());
        }
    }

    #[test]
    fn a_stream_that_ends_inside_a_frame_is_an_error() {
        let mut buf = Box::new([0u8; MAX_FRAME]);
        // inside the header
        let e = read_frame(&mut Cursor::new(vec![0u8, 0]), &mut buf).unwrap_err();
        assert!(matches!(e, FrameError::Io(ref e) if e.kind() == io::ErrorKind::UnexpectedEof));
        // inside the frame
        let mut s = 100u32.to_be_bytes().to_vec();
        s.extend([0u8; 50]);
        let e = read_frame(&mut Cursor::new(s), &mut buf).unwrap_err();
        assert!(matches!(e, FrameError::Io(ref e) if e.kind() == io::ErrorKind::UnexpectedEof));
    }

    #[test]
    fn write_frame_refuses_what_read_frame_would_refuse() {
        let mut out = Vec::new();
        assert!(matches!(
            write_frame(&mut out, &[0u8; 13]),
            Err(FrameError::Length(13))
        ));
        assert!(matches!(
            write_frame(&mut out, &vec![0u8; MAX_FRAME + 1]),
            Err(FrameError::Length(_))
        ));
        assert!(out.is_empty());
        write_frame(&mut out, &[7u8; 20]).unwrap();
        assert_eq!(&out[..4], &20u32.to_be_bytes());
    }
    #[test]
    fn the_decoder_takes_any_split_and_keeps_state_across_reads() {
        let frames = [
            frame(MIN_FRAME, 1),
            frame(1500, 2),
            frame(MAX_FRAME, 3),
            frame(60, 4),
        ];
        let mut s = Vec::new();
        for f in &frames {
            append_frame(&mut s, f);
        }
        for step in [1, 3, 4, 5, 7, 1500, 70000, 1 << 20] {
            let mut r = Chop {
                r: Cursor::new(&s),
                step,
            };
            // the smallest buffer: compaction happens on most fills
            let mut d = Decoder::new(0);
            let mut got = Vec::new();
            loop {
                while let Some(f) = d.next_frame().unwrap() {
                    got.push(f.to_vec());
                }
                if d.fill(&mut r).unwrap() == 0 {
                    break;
                }
            }
            assert_eq!(d.buffered(), 0, "step {step}");
            assert_eq!(got.len(), frames.len(), "step {step}");
            for (g, f) in got.iter().zip(&frames) {
                assert_eq!(g, f, "step {step}");
            }
        }
    }

    #[test]
    fn the_decoder_refuses_a_bad_length_before_its_body_arrives() {
        for n in [1u32, 13, 65536, u32::MAX] {
            let mut d = Decoder::new(0);
            d.fill(&mut Cursor::new(n.to_be_bytes())).unwrap();
            assert!(matches!(d.next_frame(), Err(FrameError::Length(x)) if x == n));
        }
        // a stream that ends inside a frame leaves bytes buffered
        let mut d = Decoder::new(0);
        let mut s = 100u32.to_be_bytes().to_vec();
        s.extend([0u8; 50]);
        let mut c = Cursor::new(s);
        while d.fill(&mut c).unwrap() > 0 {}
        assert!(d.next_frame().unwrap().is_none());
        assert_eq!(d.buffered(), 54);
    }

    #[test]
    fn a_zero_length_is_a_keepalive_read_as_an_empty_frame_by_both_readers() {
        let mut s = KEEPALIVE.to_vec();
        append_frame(&mut s, &frame(MIN_FRAME, 9));
        s.extend(KEEPALIVE);
        // read_frame
        let mut buf = Box::new([0u8; MAX_FRAME]);
        let mut c = Cursor::new(&s);
        assert_eq!(read_frame(&mut c, &mut buf).unwrap().unwrap(), &[] as &[u8]);
        assert_eq!(
            read_frame(&mut c, &mut buf).unwrap().unwrap().len(),
            MIN_FRAME
        );
        assert_eq!(read_frame(&mut c, &mut buf).unwrap().unwrap(), &[] as &[u8]);
        assert!(read_frame(&mut c, &mut buf).unwrap().is_none());
        // the decoder, a byte at a time
        let mut d = Decoder::new(0);
        let mut r = Chop {
            r: Cursor::new(&s),
            step: 1,
        };
        let mut got = Vec::new();
        loop {
            while let Some(f) = d.next_frame().unwrap() {
                got.push(f.len());
            }
            if d.fill(&mut r).unwrap() == 0 {
                break;
            }
        }
        assert_eq!(got, [0, MIN_FRAME, 0]);
        assert_eq!(d.buffered(), 0);
        // writing a keepalive is explicit: an empty frame is refused
        assert!(write_frame(&mut Vec::new(), &[]).is_err());
    }
}
