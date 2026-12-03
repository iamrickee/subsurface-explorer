//! Just enough TIFF for our sources: classic little-endian GeoTIFFs with one
//! 32-bit float band, striped or tiled, uncompressed / LZW / DEFLATE, with or
//! without the floating-point predictor. Covers the ImageServer clips (which
//! are sparse: all-NoData tiles have byte count 0) and GDAL's DEFLATE output.

use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;
use std::io::Read;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Georef {
    pub width: u32,
    pub height: u32,
    /// Ground coordinates of the top-left corner of the top-left pixel.
    pub x0: f64,
    pub y0: f64,
    pub sx: f64,
    pub sy: f64,
}

pub fn is_tiff(b: &[u8]) -> bool {
    b.starts_with(b"II*\0") || b.starts_with(b"MM\0*")
}

/// One IFD entry: type, count, and where its values live.
struct Field {
    typ: u16,
    count: usize,
    /// Offset of the value bytes (inline values point into the entry itself).
    at: usize,
}

struct Ifd<'a> {
    b: &'a [u8],
    fields: HashMap<u16, Field>,
}

fn type_size(t: u16) -> usize {
    match t {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 | 16 | 17 | 18 => 8,
        _ => 0,
    }
}

impl<'a> Ifd<'a> {
    fn parse(b: &'a [u8]) -> Result<Self> {
        ensure!(b.len() >= 8, "file too short for a TIFF header");
        if b.starts_with(b"II+\0") {
            bail!("BigTIFF is not supported");
        }
        ensure!(b.starts_with(b"II*\0"), "not a little-endian classic TIFF");
        let u16a = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let u32a = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let ifd = u32a(4) as usize;
        ensure!(ifd + 2 <= b.len(), "IFD offset out of range");
        let n = u16a(ifd) as usize;
        ensure!(ifd + 2 + 12 * n <= b.len(), "IFD truncated");
        let mut fields = HashMap::new();
        for i in 0..n {
            let e = ifd + 2 + 12 * i;
            let (tag, typ, count) = (u16a(e), u16a(e + 2), u32a(e + 4) as usize);
            let size = type_size(typ).saturating_mul(count);
            let at = if size <= 4 {
                e + 8
            } else {
                u32a(e + 8) as usize
            };
            ensure!(
                at.checked_add(size).is_some_and(|end| end <= b.len()),
                "tag {tag} values out of range"
            );
            fields.insert(tag, Field { typ, count, at });
        }
        Ok(Self { b, fields })
    }

    /// Integer values of a SHORT/LONG tag.
    fn ints(&self, tag: u16) -> Option<Vec<u64>> {
        let f = self.fields.get(&tag)?;
        let b = self.b;
        match f.typ {
            3 => Some(
                (0..f.count)
                    .map(|k| u64::from(u16::from_le_bytes([b[f.at + 2 * k], b[f.at + 2 * k + 1]])))
                    .collect(),
            ),
            4 => Some(
                (0..f.count)
                    .map(|k| {
                        u64::from(u32::from_le_bytes(
                            b[f.at + 4 * k..f.at + 4 * k + 4].try_into().unwrap(),
                        ))
                    })
                    .collect(),
            ),
            _ => None,
        }
    }

    fn int(&self, tag: u16) -> Option<u64> {
        self.ints(tag)?.first().copied()
    }

    fn doubles(&self, tag: u16, k: usize) -> Result<Option<Vec<f64>>> {
        let Some(f) = self.fields.get(&tag) else {
            return Ok(None);
        };
        ensure!(
            f.typ == 12 && f.count >= k,
            "tag {tag}: expected {k} doubles"
        );
        Ok(Some(
            (0..k)
                .map(|j| {
                    f64::from_le_bytes(self.b[f.at + 8 * j..f.at + 8 * j + 8].try_into().unwrap())
                })
                .collect(),
        ))
    }

    fn ascii(&self, tag: u16) -> Option<String> {
        let f = self.fields.get(&tag)?;
        (f.typ == 2).then(|| {
            String::from_utf8_lossy(&self.b[f.at..f.at + f.count])
                .trim_end_matches('\0')
                .trim()
                .to_string()
        })
    }

    fn georef(&self) -> Result<Georef> {
        let (Some(width), Some(height)) = (self.int(256), self.int(257)) else {
            bail!("missing image size");
        };
        let (Some(s), Some(t)) = (self.doubles(33550, 3)?, self.doubles(33922, 6)?) else {
            bail!("missing GeoTIFF georeferencing tags");
        };
        // Tie point maps raster (i, j) to ground (x, y); shift it to pixel (0, 0).
        Ok(Georef {
            width: width as u32,
            height: height as u32,
            x0: t[3] - t[0] * s[0],
            y0: t[4] + t[1] * s[1],
            sx: s[0],
            sy: s[1],
        })
    }
}

pub fn georef(b: &[u8]) -> Result<Georef> {
    Ifd::parse(b)?.georef()
}

/// A decoded single-band float raster. Rows run north to south, as stored.
pub struct Raster {
    pub georef: Georef,
    pub data: Vec<f32>,
}

/// Values this large are Esri/GDAL "float max" NoData markers whatever the
/// NoData tag says (the atlas grids use 3.4e38).
const HUGE: f32 = 1e30;

pub fn read_f32(b: &[u8]) -> Result<Raster> {
    let ifd = Ifd::parse(b)?;
    let georef = ifd.georef()?;
    let (w, h) = (georef.width as usize, georef.height as usize);
    let get = |tag: u16, default: u64| ifd.int(tag).unwrap_or(default);
    ensure!(get(277, 1) == 1, "expected one band, found {}", get(277, 1));
    ensure!(
        get(258, 1) == 32,
        "expected 32-bit samples, found {}",
        get(258, 1)
    );
    ensure!(
        get(339, 1) == 3,
        "expected IEEE float samples (SampleFormat 3)"
    );
    let compression = get(259, 1);
    let predictor = get(317, 1);
    ensure!(
        predictor == 1 || predictor == 3,
        "predictor {predictor} is not supported for float data"
    );
    let nodata = ifd.ascii(42113).and_then(|s| s.parse::<f64>().ok());

    // Blocks: tiles if present, else strips (full width, rows_per_strip tall).
    let (bw, bh, offsets, counts) = if let (Some(tw), Some(th)) = (ifd.int(322), ifd.int(323)) {
        (tw as usize, th as usize, ifd.ints(324), ifd.ints(325))
    } else {
        (
            w,
            get(278, h as u64).min(h as u64) as usize,
            ifd.ints(273),
            ifd.ints(279),
        )
    };
    let (Some(offsets), Some(counts)) = (offsets, counts) else {
        bail!("missing strip/tile offsets");
    };
    ensure!(bw > 0 && bh > 0, "zero block size");
    let (nbx, nby) = (w.div_ceil(bw), h.div_ceil(bh));
    ensure!(
        offsets.len() == nbx * nby && counts.len() == offsets.len(),
        "expected {} blocks, found {}",
        nbx * nby,
        offsets.len()
    );

    let mut data = vec![f32::NAN; w * h];
    let block_bytes = bw * bh * 4;
    for by in 0..nby {
        for bx in 0..nbx {
            let k = by * nbx + bx;
            let (off, len) = (offsets[k] as usize, counts[k] as usize);
            if len == 0 {
                continue; // sparse block: all NoData
            }
            ensure!(
                off.checked_add(len).is_some_and(|e| e <= b.len()),
                "block {k} out of range"
            );
            let raw = &b[off..off + len];
            let mut px = match compression {
                1 => raw.to_vec(),
                5 => weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                    .decode(raw)
                    .map_err(|e| anyhow::anyhow!("LZW block {k}: {e}"))?,
                8 | 32946 => {
                    let mut v = Vec::with_capacity(block_bytes);
                    flate2::read::ZlibDecoder::new(raw)
                        .read_to_end(&mut v)
                        .with_context(|| format!("DEFLATE block {k}"))?;
                    v
                }
                c => bail!("compression {c} is not supported"),
            };
            // Strips at the bottom may be short; tiles are always full size.
            let rows = bh.min(h - by * bh);
            let rows_stored = if ifd.int(322).is_some() { bh } else { rows };
            ensure!(
                px.len() >= bw * rows_stored * 4,
                "block {k} decoded to {} bytes, expected {}",
                px.len(),
                bw * rows_stored * 4
            );
            if predictor == 3 {
                undo_float_predictor(&mut px[..bw * rows_stored * 4], bw);
            }
            let cols = bw.min(w - bx * bw);
            for r in 0..rows {
                let dst = (by * bh + r) * w + bx * bw;
                for c in 0..cols {
                    let s = (r * bw + c) * 4;
                    data[dst + c] = f32::from_le_bytes(px[s..s + 4].try_into().unwrap());
                }
            }
        }
    }
    for v in &mut data {
        if v.abs() >= HUGE || nodata.is_some_and(|nd| f64::from(*v) == nd) {
            *v = f32::NAN;
        }
    }
    Ok(Raster { georef, data })
}

/// TIFF predictor 3: each row is byte-planed (most significant bytes first,
/// "big-endian" order per the spec) and then horizontally differenced.
fn undo_float_predictor(buf: &mut [u8], w: usize) {
    let row_bytes = w * 4;
    let mut tmp = vec![0u8; row_bytes];
    for row in buf.chunks_exact_mut(row_bytes) {
        for i in 1..row_bytes {
            row[i] = row[i].wrapping_add(row[i - 1]);
        }
        for c in 0..w {
            // Planes are MSB first; the output float is little-endian.
            tmp[c * 4 + 3] = row[c];
            tmp[c * 4 + 2] = row[w + c];
            tmp[c * 4 + 1] = row[2 * w + c];
            tmp[c * 4] = row[3 * w + c];
        }
        row.copy_from_slice(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tag {
        tag: u16,
        typ: u16,
        count: u32,
        bytes: Vec<u8>,
    }

    fn short(tag: u16, v: u16) -> Tag {
        Tag {
            tag,
            typ: 3,
            count: 1,
            bytes: v.to_le_bytes().to_vec(),
        }
    }

    fn longs(tag: u16, v: &[u32]) -> Tag {
        Tag {
            tag,
            typ: 4,
            count: v.len() as u32,
            bytes: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        }
    }

    fn doubles(tag: u16, v: &[f64]) -> Tag {
        Tag {
            tag,
            typ: 12,
            count: v.len() as u32,
            bytes: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        }
    }

    fn ascii(tag: u16, s: &str) -> Tag {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        Tag {
            tag,
            typ: 2,
            count: b.len() as u32,
            bytes: b,
        }
    }

    /// Assemble a TIFF: header, block data, IFD, out-of-line tag values.
    /// `blocks` are stored back to back; offset/bytecount tags are filled in.
    fn tiff(mut tags: Vec<Tag>, blocks: &[Vec<u8>], tiled: bool) -> Vec<u8> {
        let mut b = b"II*\0\0\0\0\0".to_vec();
        let mut offs = Vec::new();
        for blk in blocks {
            offs.push(if blk.is_empty() { 0 } else { b.len() as u32 });
            b.extend(blk);
        }
        let lens: Vec<u32> = blocks.iter().map(|x| x.len() as u32).collect();
        let (ot, ct) = if tiled { (324, 325) } else { (273, 279) };
        tags.push(longs(ot, &offs));
        tags.push(longs(ct, &lens));
        tags.sort_by_key(|t| t.tag);
        if b.len() % 2 == 1 {
            b.push(0);
        }
        let ifd = b.len();
        b[4..8].copy_from_slice(&(ifd as u32).to_le_bytes());
        let mut extra = ifd + 2 + 12 * tags.len() + 4;
        let mut tail: Vec<u8> = Vec::new();
        b.extend((tags.len() as u16).to_le_bytes());
        for t in &tags {
            b.extend(t.tag.to_le_bytes());
            b.extend(t.typ.to_le_bytes());
            b.extend(t.count.to_le_bytes());
            if t.bytes.len() <= 4 {
                let mut v = t.bytes.clone();
                v.resize(4, 0);
                b.extend(v);
            } else {
                b.extend((extra as u32).to_le_bytes());
                extra += t.bytes.len();
                tail.extend(&t.bytes);
            }
        }
        b.extend(0u32.to_le_bytes());
        b.extend(tail);
        b
    }

    fn geo_tags(w: u16, h: u16) -> Vec<Tag> {
        vec![
            short(256, w),
            short(257, h),
            short(258, 32),
            short(277, 1),
            short(339, 3),
            doubles(33550, &[10.0, 10.0, 0.0]),
            doubles(33922, &[0.0, 0.0, 0.0, 471_000.0, 4_977_000.0, 0.0]),
        ]
    }

    fn f32s(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn deflate(b: &[u8]) -> Vec<u8> {
        use flate2::write::ZlibEncoder;
        use std::io::Write;
        let mut e = ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn reads_tiepoint_and_scale() {
        let b = tiff(geo_tags(3, 2), &[f32s(&[0.0; 6])], false);
        assert!(is_tiff(&b));
        let g = georef(&b).unwrap();
        assert_eq!(
            g,
            Georef {
                width: 3,
                height: 2,
                x0: 471_000.0,
                y0: 4_977_000.0,
                sx: 10.0,
                sy: 10.0
            }
        );
        // A tie point at pixel centre (0.5, 0.5) is normalised to the corner.
        let mut tags = geo_tags(2, 2);
        tags.retain(|t| t.tag != 33922);
        tags.push(doubles(33922, &[0.5, 0.5, 0.0, 15.0, 85.0, 0.0]));
        tags.retain(|t| t.tag != 33550);
        tags.push(doubles(33550, &[30.0, 30.0, 0.0]));
        let g = georef(&tiff(tags, &[f32s(&[0.0; 4])], false)).unwrap();
        assert_eq!((g.x0, g.y0), (0.0, 100.0));
    }

    #[test]
    fn rejects_error_pages() {
        assert!(!is_tiff(b"{\"error\":{\"code\":500}}"));
        assert!(georef(b"{\"error\":{\"code\":500}}").is_err());
    }

    #[test]
    fn reads_strips_with_nodata() {
        // 3x3, two strips (2 rows + 1 short row), uncompressed.
        let mut tags = geo_tags(3, 3);
        tags.push(short(278, 2));
        tags.push(short(259, 1));
        tags.push(ascii(42113, "-9999"));
        let v = [1.0, 2.0, 3.0, 4.0, -9999.0, 6.0, 7.0, 3.4e38, 9.0];
        let r = read_f32(&tiff(tags, &[f32s(&v[..6]), f32s(&v[6..])], false)).unwrap();
        assert_eq!(&r.data[..4], &[1.0, 2.0, 3.0, 4.0]);
        assert!(r.data[4].is_nan() && r.data[7].is_nan());
        assert_eq!(r.data[8], 9.0);
    }

    #[test]
    fn reads_sparse_deflate_tiles_with_float_predictor() {
        // 3x2 image in 2x2 tiles: tile (0,0) DEFLATE + predictor 3,
        // tile (1,0) sparse (byte count 0), padded to full tile size.
        let tile = [10.5f32, -2.25, 100.0, 7.0];
        // Apply predictor 3 forward: byte planes (MSB first) then differencing.
        let mut planes = Vec::new();
        for row in tile.chunks(2) {
            let mut p = vec![0u8; 8];
            for (c, v) in row.iter().enumerate() {
                let b = v.to_le_bytes();
                p[c] = b[3];
                p[2 + c] = b[2];
                p[4 + c] = b[1];
                p[6 + c] = b[0];
            }
            for i in (1..8).rev() {
                p[i] = p[i].wrapping_sub(p[i - 1]);
            }
            planes.extend(p);
        }
        let mut tags = geo_tags(3, 2);
        tags.extend([short(322, 2), short(323, 2), short(259, 8), short(317, 3)]);
        let r = read_f32(&tiff(tags, &[deflate(&planes), vec![]], true)).unwrap();
        assert_eq!(r.data[0], 10.5);
        assert_eq!(r.data[1], -2.25);
        assert!(r.data[2].is_nan());
        assert_eq!(r.data[3], 100.0);
        assert_eq!(r.data[4], 7.0);
        assert!(r.data[5].is_nan());
    }

    #[test]
    fn reads_lzw() {
        let v = [5.0f32, 6.0, 7.0, 8.0];
        let lzw = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
            .encode(&f32s(&v))
            .unwrap();
        let mut tags = geo_tags(2, 2);
        tags.push(short(259, 5));
        let r = read_f32(&tiff(tags, &[lzw], false)).unwrap();
        assert_eq!(r.data, v);
    }
}
