//! Low-level codec for the county package binaries (`*.bin`).
//!
//! Every file starts with a 16-byte header:
//!
//! ```text
//! 0   magic   b"MNSX"
//! 4   kind    u8   (see [`Kind`])
//! 5   flags   u8   bit 0: body stored as-is (its parts are compressed individually)
//! 6   version u16  (format version of that kind)
//! 8   len     u64  (uncompressed body length)
//! 16  body    one zstd frame, or the raw body when stored
//! ```
//!
//! The body is a flat sequence of little-endian fields written by [`Writer`]
//! and read back in the same order by [`Reader`]. Arrays are length-prefixed
//! (`u32` count). There is no self-description beyond the header: each kind's
//! layout is defined by its `encode`/`decode` pair in [`crate::package`],
//! and round-trip tests pin it down.
//!
//! Pure Rust (ruzstd) so the same code decodes in the browser.

use std::fmt;

pub const MAGIC: [u8; 4] = *b"MNSX";
const HEADER: usize = 16;
/// Refuse to inflate a body larger than this (corrupt or hostile length field).
const MAX_BODY: u64 = 2 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Dem = 1,
    Wells = 2,
    Intervals = 3,
    Picks = 4,
    Geology = 5,
    Lines = 6,
    /// A DEM's index in the split (web) layout: level headers, coarse levels inline.
    DemIndex = 7,
    /// One chunk of a split DEM's tiles.
    DemChunk = 8,
}

#[derive(Debug)]
pub enum Error {
    Header(String),
    Truncated {
        want: usize,
        at: usize,
        len: usize,
    },
    Invalid(String),
    /// A tile of a split DEM whose chunk hasn't been downloaded yet.
    NotLoaded,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Header(m) => write!(f, "bad package header: {m}"),
            Error::Truncated { want, at, len } => {
                write!(
                    f,
                    "package body truncated: need {want} bytes at {at} of {len}"
                )
            }
            Error::Invalid(m) => write!(f, "invalid package data: {m}"),
            Error::NotLoaded => write!(f, "tile not downloaded yet"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn invalid<T>(m: impl Into<String>) -> Result<T> {
    Err(Error::Invalid(m.into()))
}

const STORED: u8 = 1;

/// Compress `body` and prepend the header.
pub fn seal(kind: Kind, version: u16, body: &[u8]) -> Vec<u8> {
    let mut out = header(kind, 0, version, body.len());
    out.extend(zstd_compress(body));
    out
}

/// Prepend the header to a body whose parts are already compressed.
pub fn seal_stored(kind: Kind, version: u16, body: &[u8]) -> Vec<u8> {
    let mut out = header(kind, STORED, version, body.len());
    out.extend(body);
    out
}

fn header(kind: Kind, flags: u8, version: u16, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + len / 3);
    out.extend(MAGIC);
    out.push(kind as u8);
    out.push(flags);
    out.extend(version.to_le_bytes());
    out.extend((len as u64).to_le_bytes());
    out
}

/// Check the header and return the body (decompressed unless stored).
pub fn open(bytes: &[u8], kind: Kind, version: u16) -> Result<std::borrow::Cow<'_, [u8]>> {
    if bytes.len() < HEADER || bytes[..4] != MAGIC {
        return Err(Error::Header("not a county package file".into()));
    }
    if bytes[4] != kind as u8 {
        return Err(Error::Header(format!(
            "expected kind {kind:?} ({}), found {}",
            kind as u8, bytes[4]
        )));
    }
    let v = u16::from_le_bytes([bytes[6], bytes[7]]);
    if v != version {
        return Err(Error::Header(format!(
            "{kind:?} format version {v}, this build reads {version}"
        )));
    }
    let len = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    if len > MAX_BODY {
        return Err(Error::Header(format!("body length {len} is implausible")));
    }
    let body: std::borrow::Cow<'_, [u8]> = if bytes[5] & STORED != 0 {
        bytes[HEADER..].into()
    } else {
        zstd_decompress(&bytes[HEADER..], len as usize)?.into()
    };
    if body.len() as u64 != len {
        return Err(Error::Header(format!(
            "body is {} bytes, header says {len}",
            body.len()
        )));
    }
    Ok(body)
}

pub fn zstd_compress(data: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
}

pub fn zstd_decompress(frame: &[u8], size_hint: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut src = frame;
    let mut dec = ruzstd::decoding::StreamingDecoder::new(&mut src)
        .map_err(|e| Error::Header(format!("zstd: {e}")))?;
    let mut out = Vec::with_capacity(size_hint);
    dec.read_to_end(&mut out)
        .map_err(|e| Error::Header(format!("zstd: {e}")))?;
    Ok(out)
}

/// Appends little-endian fields to a body.
#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

macro_rules! put_num {
    ($($name:ident, $names:ident: $t:ty;)*) => {$(
        pub fn $name(&mut self, v: $t) {
            self.buf.extend(v.to_le_bytes());
        }
        pub fn $names(&mut self, v: &[$t]) {
            self.put_len(v.len());
            for x in v {
                self.buf.extend(x.to_le_bytes());
            }
        }
    )*};
}

impl Writer {
    put_num! {
        u8, u8s: u8;
        u16, u16s: u16;
        u32, u32s: u32;
        u64, u64s: u64;
        f32, f32s: f32;
        f64, f64s: f64;
    }

    fn put_len(&mut self, n: usize) {
        self.u32(u32::try_from(n).expect("array longer than u32::MAX"));
    }

    pub fn str(&mut self, s: &str) {
        self.u8s(s.as_bytes());
    }

    pub fn strs(&mut self, v: &[String]) {
        self.put_len(v.len());
        for s in v {
            self.str(s);
        }
    }

    /// Raw bytes without a length prefix (caller knows the size).
    pub fn raw(&mut self, b: &[u8]) {
        self.buf.extend(b);
    }
}

/// Reads fields back in the order they were written.
pub struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

macro_rules! get_num {
    ($($name:ident, $names:ident: $t:ty;)*) => {$(
        pub fn $name(&mut self) -> Result<$t> {
            const N: usize = std::mem::size_of::<$t>();
            Ok(<$t>::from_le_bytes(self.take(N)?.try_into().unwrap()))
        }
        pub fn $names(&mut self) -> Result<Vec<$t>> {
            const N: usize = std::mem::size_of::<$t>();
            let n = self.len()?;
            let raw = self.take(n.checked_mul(N).ok_or_else(|| Error::Invalid("array size overflow".into()))?)?;
            Ok(raw.chunks_exact(N).map(|c| <$t>::from_le_bytes(c.try_into().unwrap())).collect())
        }
    )*};
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, at: 0 }
    }

    get_num! {
        u8, u8s: u8;
        u16, u16s: u16;
        u32, u32s: u32;
        u64, u64s: u64;
        f32, f32s: f32;
        f64, f64s: f64;
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len());
        let Some(end) = end else {
            return Err(Error::Truncated {
                want: n,
                at: self.at,
                len: self.b.len(),
            });
        };
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn len(&mut self) -> Result<usize> {
        Ok(self.u32()? as usize)
    }

    pub fn str(&mut self) -> Result<String> {
        let n = self.len()?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|e| Error::Invalid(e.to_string()))
    }

    pub fn strs(&mut self) -> Result<Vec<String>> {
        let n = self.len()?;
        // Each string needs at least its 4-byte length, so bound n by the remaining bytes.
        if n > (self.b.len() - self.at) / 4 {
            return invalid(format!("string count {n} exceeds remaining data"));
        }
        (0..n).map(|_| self.str()).collect()
    }

    /// Error unless every byte was consumed (catches layout drift).
    pub fn finish(self) -> Result<()> {
        if self.at == self.b.len() {
            Ok(())
        } else {
            invalid(format!(
                "{} trailing bytes after decode",
                self.b.len() - self.at
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_round_trip() {
        let mut w = Writer::default();
        w.u8(7);
        w.u16s(&[1, 65535]);
        w.f32s(&[f32::NAN, -0.5, 1e30]);
        w.f64(470_910.25);
        w.strs(&["QFUB".into(), "".into(), "sand, brown — ü".into()]);
        w.u32s(&[]);
        let sealed = seal(Kind::Wells, 3, &w.buf);
        let body = open(&sealed, Kind::Wells, 3).unwrap();
        let mut r = Reader::new(&body);
        assert_eq!(r.u8().unwrap(), 7);
        assert_eq!(r.u16s().unwrap(), [1, 65535]);
        let f = r.f32s().unwrap();
        assert!(f[0].is_nan() && f[1] == -0.5 && f[2] == 1e30);
        assert_eq!(r.f64().unwrap(), 470_910.25);
        assert_eq!(r.strs().unwrap(), ["QFUB", "", "sand, brown — ü"]);
        assert!(r.u32s().unwrap().is_empty());
        r.finish().unwrap();
    }

    #[test]
    fn rejects_wrong_kind_version_and_truncation() {
        let sealed = seal(Kind::Picks, 1, &[1, 2, 3]);
        assert!(open(&sealed, Kind::Wells, 1).is_err());
        assert!(open(&sealed, Kind::Picks, 2).is_err());
        assert!(open(&sealed[..sealed.len() - 2], Kind::Picks, 1).is_err());
        assert!(open(b"MNSX", Kind::Picks, 1).is_err());
        let stored = seal_stored(Kind::Dem, 1, &[9, 8, 7]);
        assert_eq!(&*open(&stored, Kind::Dem, 1).unwrap(), &[9, 8, 7]);
        assert!(open(&stored[..stored.len() - 1], Kind::Dem, 1).is_err());
        let body = [5u8, 0, 0, 0, 1];
        let mut r = Reader::new(&body);
        assert!(r.u8s().is_err());
        let mut r = Reader::new(&[1, 2]);
        r.u8().unwrap();
        assert!(r.finish().is_err());
    }

    #[test]
    fn compresses_repetitive_data() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 7) as u8).collect();
        let c = zstd_compress(&data);
        assert!(c.len() < data.len() / 20, "{} bytes", c.len());
        assert_eq!(zstd_decompress(&c, data.len()).unwrap(), data);
    }
}
