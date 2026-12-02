//! Just enough TIFF to check an ImageServer response: a valid classic
//! little-endian TIFF and where it sits on the ground (GeoTIFF tie point and
//! pixel scale). Pixel decoding happens in `ingest build`, not here.

use anyhow::{Result, bail, ensure};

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

pub fn georef(b: &[u8]) -> Result<Georef> {
    ensure!(b.starts_with(b"II*\0"), "not a little-endian classic TIFF");
    let u16a = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32a = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let f64a = |o: usize| f64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let ifd = u32a(4) as usize;
    ensure!(ifd + 2 <= b.len(), "IFD offset out of range");
    let n = u16a(ifd) as usize;
    ensure!(ifd + 2 + 12 * n <= b.len(), "IFD truncated");
    let (mut w, mut h, mut scale, mut tie) = (None, None, None, None);
    for i in 0..n {
        let e = ifd + 2 + 12 * i;
        let (tag, typ, count) = (u16a(e), u16a(e + 2), u32a(e + 4) as usize);
        let val = || {
            if typ == 3 {
                u32::from(u16a(e + 8))
            } else {
                u32a(e + 8)
            }
        };
        let doubles = |k: usize| -> Result<Vec<f64>> {
            ensure!(typ == 12 && count >= k, "tag {tag}: expected {k} doubles");
            let o = u32a(e + 8) as usize;
            ensure!(o + 8 * k <= b.len(), "tag {tag} out of range");
            Ok((0..k).map(|j| f64a(o + 8 * j)).collect())
        };
        match tag {
            256 => w = Some(val()),
            257 => h = Some(val()),
            33550 => scale = Some(doubles(3)?),
            33922 => tie = Some(doubles(6)?),
            _ => {}
        }
    }
    let (Some(width), Some(height), Some(s), Some(t)) = (w, h, scale, tie) else {
        bail!("missing size or GeoTIFF georeferencing tags");
    };
    // Tie point maps raster (i, j) to ground (x, y); shift it to pixel (0, 0).
    Ok(Georef {
        width,
        height,
        x0: t[3] - t[0] * s[0],
        y0: t[4] + t[1] * s[1],
        sx: s[0],
        sy: s[1],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a tiny GeoTIFF header with the tags `georef` reads.
    fn header(w: u32, h: u32, scale: [f64; 3], tie: [f64; 6]) -> Vec<u8> {
        let mut b = b"II*\0".to_vec();
        b.extend(8u32.to_le_bytes());
        let entries: u16 = 4;
        let data_off = 8 + 2 + 12 * entries as u32 + 4;
        b.extend(entries.to_le_bytes());
        let mut ent = |tag: u16, typ: u16, count: u32, v: u32| {
            b.extend(tag.to_le_bytes());
            b.extend(typ.to_le_bytes());
            b.extend(count.to_le_bytes());
            b.extend(v.to_le_bytes());
        };
        ent(256, 4, 1, w);
        ent(257, 3, 1, h);
        ent(33550, 12, 3, data_off);
        ent(33922, 12, 6, data_off + 24);
        b.extend(0u32.to_le_bytes());
        for v in scale.iter().chain(tie.iter()) {
            b.extend(v.to_le_bytes());
        }
        b
    }

    #[test]
    fn reads_tiepoint_and_scale() {
        let b = header(
            1800,
            1200,
            [10.0, 10.0, 0.0],
            [0.0, 0.0, 0.0, 471_000.0, 4_977_000.0, 0.0],
        );
        assert!(is_tiff(&b));
        let g = georef(&b).unwrap();
        assert_eq!(
            g,
            Georef {
                width: 1800,
                height: 1200,
                x0: 471_000.0,
                y0: 4_977_000.0,
                sx: 10.0,
                sy: 10.0
            }
        );
        // A tie point at pixel centre (0.5, 0.5) is normalised to the corner.
        let b = header(2, 2, [30.0, 30.0, 0.0], [0.5, 0.5, 0.0, 15.0, 85.0, 0.0]);
        let g = georef(&b).unwrap();
        assert_eq!((g.x0, g.y0), (0.0, 100.0));
    }

    #[test]
    fn rejects_error_pages() {
        assert!(!is_tiff(b"{\"error\":{\"code\":500}}"));
        assert!(georef(b"{\"error\":{\"code\":500}}").is_err());
    }
}
