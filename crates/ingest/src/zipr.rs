//! Minimal ZIP reader that works over byte ranges, so we can list a remote
//! archive and pull out only the members we need without downloading it whole.
//!
//! Supports stored and deflated members, ZIP64 sizes/offsets, and data
//! descriptors. Every extracted member is checked against the CRC-32 and size
//! in the central directory. Member names are treated as untrusted: absolute
//! paths, `..`, drive letters and backslashes are rejected.

use crate::net::Http;
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

/// Something we can read byte ranges from.
pub trait Source {
    fn len(&self) -> u64;
    /// Reader over `[start, end)`.
    fn read(&self, start: u64, end: u64) -> Result<Box<dyn Read + '_>>;
}

pub struct LocalFile {
    path: PathBuf,
    len: u64,
}

impl LocalFile {
    pub fn open(path: &Path) -> Result<Self> {
        let len = fs::metadata(path)
            .with_context(|| format!("stat {}", path.display()))?
            .len();
        Ok(Self {
            path: path.to_path_buf(),
            len,
        })
    }
}

impl Source for LocalFile {
    fn len(&self) -> u64 {
        self.len
    }
    fn read(&self, start: u64, end: u64) -> Result<Box<dyn Read + '_>> {
        let mut f = fs::File::open(&self.path)?;
        f.seek(SeekFrom::Start(start))?;
        Ok(Box::new(
            io::BufReader::with_capacity(1 << 20, f).take(end - start),
        ))
    }
}

pub struct Remote<'a> {
    http: &'a Http,
    url: String,
    len: u64,
}

impl<'a> Remote<'a> {
    pub fn open(http: &'a Http, url: &str) -> Result<Self> {
        Ok(Self {
            http,
            url: url.to_string(),
            len: http.length(url)?,
        })
    }
}

impl Source for Remote<'_> {
    fn len(&self) -> u64 {
        self.len
    }
    fn read(&self, start: u64, end: u64) -> Result<Box<dyn Read + '_>> {
        Ok(Box::new(io::BufReader::with_capacity(
            1 << 20,
            self.http.range(&self.url, start, end)?,
        )))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub name: String,
    pub flags: u16,
    pub method: u16,
    pub crc32: u32,
    pub csize: u64,
    pub size: u64,
    pub offset: u64,
}

impl Member {
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

pub struct Archive {
    pub members: Vec<Member>,
    /// Offset of the central directory = end of the last member's data.
    pub cd_offset: u64,
}

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn read_all(src: &dyn Source, start: u64, end: u64) -> Result<Vec<u8>> {
    let mut v = Vec::with_capacity((end - start) as usize);
    src.read(start, end)?.read_to_end(&mut v)?;
    ensure!(
        v.len() as u64 == end - start,
        "short read at {start}..{end}"
    );
    Ok(v)
}

/// Read the central directory.
pub fn open(src: &dyn Source) -> Result<Archive> {
    let len = src.len();
    ensure!(len >= 22, "too small to be a zip");
    let tail_start = len.saturating_sub(22 + 65_535);
    let tail = read_all(src, tail_start, len)?;
    let eocd = (0..=tail.len() - 22)
        .rev()
        .find(|&i| u32le(&tail, i) == 0x0605_4b50)
        .ok_or_else(|| anyhow!("end of central directory not found"))?;
    let mut count = u64::from(u16le(&tail, eocd + 10));
    let mut cd_size = u64::from(u32le(&tail, eocd + 12));
    let mut cd_offset = u64::from(u32le(&tail, eocd + 16));
    if count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        ensure!(
            eocd >= 20 && u32le(&tail, eocd - 20) == 0x0706_4b50,
            "ZIP64 locator missing"
        );
        let rec = u64le(&tail, eocd - 20 + 8);
        let z = read_all(src, rec, rec + 56)?;
        ensure!(u32le(&z, 0) == 0x0606_4b50, "bad ZIP64 end record");
        count = u64le(&z, 32);
        cd_size = u64le(&z, 40);
        cd_offset = u64le(&z, 48);
    }
    ensure!(
        cd_offset + cd_size <= len,
        "central directory beyond end of file"
    );
    let cd = read_all(src, cd_offset, cd_offset + cd_size)?;
    let members = parse_central_directory(&cd, count)?;
    Ok(Archive { members, cd_offset })
}

fn parse_central_directory(cd: &[u8], count: u64) -> Result<Vec<Member>> {
    let mut out = Vec::with_capacity(count as usize);
    let mut p = 0usize;
    for i in 0..count {
        ensure!(
            p + 46 <= cd.len() && u32le(cd, p) == 0x0201_4b50,
            "bad central header #{i}"
        );
        let flags = u16le(cd, p + 8);
        let method = u16le(cd, p + 10);
        let crc32 = u32le(cd, p + 16);
        let mut csize = u64::from(u32le(cd, p + 20));
        let mut size = u64::from(u32le(cd, p + 24));
        let nlen = u16le(cd, p + 28) as usize;
        let xlen = u16le(cd, p + 30) as usize;
        let clen = u16le(cd, p + 32) as usize;
        let mut offset = u64::from(u32le(cd, p + 42));
        ensure!(
            p + 46 + nlen + xlen + clen <= cd.len(),
            "central header #{i} overruns"
        );
        let name = String::from_utf8_lossy(&cd[p + 46..p + 46 + nlen]).into_owned();
        // ZIP64 extra field: only the fields saturated in the fixed header are present, in order.
        let mut x = &cd[p + 46 + nlen..p + 46 + nlen + xlen];
        while x.len() >= 4 {
            let (id, n) = (u16le(x, 0), u16le(x, 2) as usize);
            let body = &x[4..(4 + n).min(x.len())];
            if id == 0x0001 {
                let mut q = 0;
                for field in [&mut size, &mut csize, &mut offset] {
                    if *field == 0xFFFF_FFFF && q + 8 <= body.len() {
                        *field = u64le(body, q);
                        q += 8;
                    }
                }
            }
            x = &x[(4 + n).min(x.len())..];
        }
        out.push(Member {
            name,
            flags,
            method,
            crc32,
            csize,
            size,
            offset,
        });
        p += 46 + nlen + xlen + clen;
    }
    Ok(out)
}

/// Map an archive member name onto a path under `root`, refusing anything
/// that could escape it.
pub fn safe_join(root: &Path, name: &str) -> Option<PathBuf> {
    if name.contains('\\') || name.contains(':') || name.starts_with('/') {
        return None;
    }
    let rel = Path::new(name.trim_end_matches('/'));
    let mut out = root.to_path_buf();
    for c in rel.components() {
        match c {
            Component::Normal(s) => out.push(s),
            _ => return None,
        }
    }
    (out != root).then_some(out)
}

#[derive(Default, Debug)]
pub struct Stats {
    pub fetched: u64,
    pub fetched_bytes: u64,
    pub skipped: u64,
}

/// Extract `wanted` (indices into `arc.members`) under `root`. Members already
/// on disk with the right size and CRC are skipped. Adjacent members are
/// fetched in one range request.
pub fn extract(src: &dyn Source, arc: &Archive, wanted: &[usize], root: &Path) -> Result<Stats> {
    // End of each member's bytes = start of the next member in file order.
    let mut by_offset: Vec<usize> = (0..arc.members.len()).collect();
    by_offset.sort_by_key(|&i| arc.members[i].offset);
    let mut end = vec![arc.cd_offset; arc.members.len()];
    for w in by_offset.windows(2) {
        end[w[0]] = arc.members[w[1]].offset;
    }

    let mut stats = Stats::default();
    let mut todo = Vec::new();
    for &i in wanted {
        let m = &arc.members[i];
        let dest =
            safe_join(root, &m.name).ok_or_else(|| anyhow!("unsafe member name {:?}", m.name))?;
        if m.is_dir() {
            fs::create_dir_all(&dest)?;
            continue;
        }
        ensure!(m.flags & 1 == 0, "encrypted member {}", m.name);
        ensure!(
            m.method == 0 || m.method == 8,
            "unsupported compression {} for {}",
            m.method,
            m.name
        );
        if dest.is_file() && crate::util::crc32_file(&dest)? == (m.size, m.crc32) {
            stats.skipped += 1;
            continue;
        }
        todo.push((i, dest));
    }
    todo.sort_by_key(|(i, _)| arc.members[*i].offset);

    const MAX_RUN: u64 = 64 << 20;
    let total = todo.len();
    let mut k = 0;
    while k < todo.len() {
        // Grow a run of members that are contiguous in the archive.
        let start = arc.members[todo[k].0].offset;
        let mut j = k + 1;
        while j < todo.len()
            && arc.members[todo[j].0].offset == end[todo[j - 1].0]
            && end[todo[j].0] - start <= MAX_RUN
        {
            j += 1;
        }
        let run_end = end[todo[j - 1].0];
        let mut done = k;
        let mut attempt = 0;
        while done < j {
            let first = arc.members[todo[done].0].offset;
            let res = (|| -> Result<()> {
                let mut r = src.read(first, run_end)?;
                while done < j {
                    let (i, dest) = &todo[done];
                    let m = &arc.members[*i];
                    let consumed = extract_one(&mut r, m, dest)?;
                    // Skip any data descriptor up to the next member.
                    let rest = end[*i] - m.offset - consumed;
                    io::copy(&mut (&mut r).take(rest), &mut io::sink())?;
                    stats.fetched += 1;
                    stats.fetched_bytes += m.size;
                    done += 1;
                }
                Ok(())
            })();
            if let Err(e) = res {
                attempt += 1;
                if attempt >= 4 {
                    return Err(e.context(format!("extracting {}", arc.members[todo[done].0].name)));
                }
                eprintln!("    retrying after error: {e:#}");
                std::thread::sleep(crate::util::backoff(attempt));
            }
        }
        k = j;
        eprint!(
            "\r    {k}/{total} members, {:.1} MB",
            stats.fetched_bytes as f64 / 1e6
        );
    }
    if total > 0 {
        eprintln!();
    }
    Ok(stats)
}

/// Read one local header + data from `r`, write it to `dest` atomically.
/// Returns bytes consumed from `r`.
fn extract_one(r: &mut dyn Read, m: &Member, dest: &Path) -> Result<u64> {
    let mut h = [0u8; 30];
    r.read_exact(&mut h)?;
    ensure!(
        u32le(&h, 0) == 0x0403_4b50,
        "bad local header for {}",
        m.name
    );
    let skip = u64::from(u16le(&h, 26)) + u64::from(u16le(&h, 28));
    io::copy(&mut r.take(skip), &mut io::sink())?;
    let data = r.take(m.csize);
    let mut dec: Box<dyn Read> = match m.method {
        0 => Box::new(data),
        8 => Box::new(flate2::read::DeflateDecoder::new(data)),
        x => bail!("compression method {x}"),
    };
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)?;
    }
    let part = crate::util::part_path(dest);
    let mut out = io::BufWriter::new(fs::File::create(&part)?);
    let mut crc = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut n = 0u64;
    loop {
        let k = dec.read(&mut buf)?;
        if k == 0 {
            break;
        }
        crc.update(&buf[..k]);
        out.write_all(&buf[..k])?;
        n += k as u64;
    }
    out.flush()?;
    drop(out);
    drop(dec);
    let crc = crc.finalize();
    if n != m.size || crc != m.crc32 {
        let _ = fs::remove_file(&part);
        bail!(
            "{}: got {n} bytes crc {crc:08x}, expected {} bytes crc {:08x}",
            m.name,
            m.size,
            m.crc32
        );
    }
    fs::rename(&part, dest)?;
    Ok(30 + skip + m.csize)
}

/// Tab-separated member listing (one row per member) used as the provenance record.
pub fn listing_tsv(arc: &Archive, extracted: &[bool]) -> String {
    let mut s = String::from("name\tmethod\tcompressed\tsize\tcrc32\toffset\textracted\n");
    for (m, x) in arc.members.iter().zip(extracted) {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\t{:08x}\t{}\t{}\n",
            m.name,
            m.method,
            m.csize,
            m.size,
            m.crc32,
            m.offset,
            if *x { "y" } else { "n" }
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder};

    /// In-memory source for tests.
    struct Mem(Vec<u8>);
    impl Source for Mem {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read(&self, s: u64, e: u64) -> Result<Box<dyn Read + '_>> {
            Ok(Box::new(&self.0[s as usize..e as usize]))
        }
    }

    /// Build a zip by hand: (name, data, deflate?, with data descriptor?).
    fn build(entries: &[(&str, &[u8], bool, bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data, deflate, dd) in entries {
            let crc = crc32fast::hash(data);
            let body = if *deflate {
                let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let flags: u16 = if *dd { 8 } else { 0 };
            let off = out.len() as u32;
            let (lcrc, lc, lu) = if *dd {
                (0, 0, 0)
            } else {
                (crc, body.len() as u32, data.len() as u32)
            };
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend(20u16.to_le_bytes());
            out.extend(flags.to_le_bytes());
            out.extend(method.to_le_bytes());
            out.extend([0u8; 4]);
            out.extend(lcrc.to_le_bytes());
            out.extend(lc.to_le_bytes());
            out.extend(lu.to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(name.as_bytes());
            out.extend(&body);
            if *dd {
                out.extend(0x0807_4b50u32.to_le_bytes());
                out.extend(crc.to_le_bytes());
                out.extend((body.len() as u32).to_le_bytes());
                out.extend((data.len() as u32).to_le_bytes());
            }
            cd.extend(0x0201_4b50u32.to_le_bytes());
            cd.extend(20u16.to_le_bytes());
            cd.extend(20u16.to_le_bytes());
            cd.extend(flags.to_le_bytes());
            cd.extend(method.to_le_bytes());
            cd.extend([0u8; 4]);
            cd.extend(crc.to_le_bytes());
            cd.extend((body.len() as u32).to_le_bytes());
            cd.extend((data.len() as u32).to_le_bytes());
            cd.extend((name.len() as u16).to_le_bytes());
            cd.extend([0u8; 12]);
            cd.extend(off.to_le_bytes());
            cd.extend(name.as_bytes());
        }
        let cd_off = out.len() as u32;
        out.extend(&cd);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((cd.len() as u32).to_le_bytes());
        out.extend(cd_off.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ingest-zipr-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn lists_and_extracts_selected_members() {
        let big: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let zip = build(&[
            ("a/", b"", false, false),
            ("a/one.txt", b"hello", false, false),
            ("a/two.bin", &big, true, true),
            ("a/three.txt", b"skip me", true, false),
            ("a/four.txt", b"world", true, false),
        ]);
        let src = Mem(zip);
        let arc = open(&src).unwrap();
        assert_eq!(arc.members.len(), 5);
        assert_eq!(arc.members[2].size, big.len() as u64);

        let root = tmp("extract");
        let s = extract(&src, &arc, &[0, 1, 2, 4], &root).unwrap();
        assert_eq!((s.fetched, s.skipped), (3, 0));
        assert_eq!(fs::read(root.join("a/one.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(root.join("a/two.bin")).unwrap(), big);
        assert_eq!(fs::read(root.join("a/four.txt")).unwrap(), b"world");
        assert!(!root.join("a/three.txt").exists());

        // Second run: everything verified by CRC and skipped.
        let s = extract(&src, &arc, &[1, 2, 4], &root).unwrap();
        assert_eq!((s.fetched, s.skipped), (0, 3));

        // A corrupted file on disk is detected and re-fetched.
        fs::write(root.join("a/four.txt"), b"WORLD").unwrap();
        let s = extract(&src, &arc, &[4], &root).unwrap();
        assert_eq!((s.fetched, s.skipped), (1, 0));
        assert_eq!(fs::read(root.join("a/four.txt")).unwrap(), b"world");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn corrupt_data_fails_crc() {
        let mut zip = build(&[("x.txt", b"hello world", false, false)]);
        zip[30 + 5] ^= 0xFF; // flip a byte inside the stored data
        let src = Mem(zip);
        let arc = open(&src).unwrap();
        let root = tmp("crc");
        let err = extract(&src, &arc, &[0], &root).unwrap_err();
        assert!(format!("{err:#}").contains("crc"), "{err:#}");
        assert!(!root.join("x.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_escaping_names() {
        let root = Path::new("/data/atlas");
        assert_eq!(
            safe_join(root, "c55_dvd/spatial/a.gdb/x"),
            Some(root.join("c55_dvd/spatial/a.gdb/x"))
        );
        for bad in [
            "../evil",
            "a/../../evil",
            "/etc/passwd",
            "C:/x",
            "a\\..\\b",
            "",
        ] {
            assert_eq!(safe_join(root, bad), None, "{bad}");
        }
    }
}
