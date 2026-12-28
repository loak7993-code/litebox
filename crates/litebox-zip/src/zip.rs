//! ZIP archive reader/writer. No dependencies, no compression beyond what
//! `inflate` provides. APKs are plain ZIPs with deflate entries.
//!
//! The reader treats archive bytes as untrusted: all offsets/sizes are
//! checked for overflow and range, entry output is bounded, and malformed
//! archives produce `ZipError` rather than panicking.

use crate::crc32::crc32;
use crate::inflate::inflate_bounded;
use std::collections::HashMap;

const SIG_LOCAL: u32 = 0x0403_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_EOCD64: u32 = 0x0606_4b50;
const SIG_LOC64: u32 = 0x0706_4b50;

const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

/// Upper bound on a single decompressed entry, to keep crafted archives from
/// exhausting memory through declared sizes or deflate bombs.
const MAX_ENTRY_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ZipEntry {
    pub name: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub method: u16,
    pub crc: u32,
    pub local_header_offset: u64,
    pub is_dir: bool,
}

#[derive(Debug, Clone)]
pub enum ZipError {
    NotFound(String),
    Corrupt(String),
    Unsupported(String),
}

impl std::fmt::Display for ZipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZipError::NotFound(n) => write!(f, "zip entry not found: {n}"),
            ZipError::Corrupt(m) => write!(f, "zip corrupt: {m}"),
            ZipError::Unsupported(m) => write!(f, "zip unsupported: {m}"),
        }
    }
}
impl std::error::Error for ZipError {}

impl From<crate::inflate::InflateError> for ZipError {
    fn from(e: crate::inflate::InflateError) -> Self {
        ZipError::Corrupt(e.0)
    }
}

fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let s = b.get(off..end)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}
fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let s = b.get(off..end)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn rd_u64le(b: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let s = b.get(off..end)?;
    Some(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

pub struct ZipArchive<'a> {
    data: &'a [u8],
    entries: Vec<ZipEntry>,
    by_name: HashMap<String, usize>,
}

impl<'a> ZipArchive<'a> {
    pub fn open(data: &'a [u8]) -> Result<Self, ZipError> {
        let eocd = find_eocd(data).ok_or_else(|| {
            ZipError::Corrupt("end of central directory not found (not a zip?)".into())
        })?;
        let mut total_entries = rd_u16(data, eocd + 10)
            .ok_or_else(|| ZipError::Corrupt("truncated end of central directory".into()))?
            as u64;
        let mut cd_offset = rd_u32(data, eocd + 16)
            .ok_or_else(|| ZipError::Corrupt("truncated end of central directory".into()))?
            as u64;
        // ZIP64: EOCD may claim 0xFFFF / 0xFFFFFFFF
        if total_entries == 0xFFFF || cd_offset == 0xFFFF_FFFF {
            // find ZIP64 EOCD locator: signature right before EOCD (20 bytes)
            if eocd >= 20 && rd_u32(data, eocd - 20) == Some(SIG_LOC64) {
                let eocd64_off = rd_u64le(data, eocd - 12).and_then(|v| usize::try_from(v).ok());
                if let Some(eocd64_off) = eocd64_off {
                    if eocd64_off
                        .checked_add(56)
                        .is_some_and(|end| end <= data.len())
                        && rd_u32(data, eocd64_off) == Some(SIG_EOCD64)
                    {
                        total_entries = rd_u64le(data, eocd64_off + 32)
                            .ok_or_else(|| ZipError::Corrupt("truncated zip64 EOCD".into()))?;
                        cd_offset = rd_u64le(data, eocd64_off + 48)
                            .ok_or_else(|| ZipError::Corrupt("truncated zip64 EOCD".into()))?;
                    }
                }
            }
        }
        let mut p = usize::try_from(cd_offset)
            .map_err(|_| ZipError::Corrupt("central directory offset out of range".into()))?;
        if p > data.len() {
            return Err(ZipError::Corrupt(
                "central directory offset out of range".into(),
            ));
        }
        let count = usize::try_from(total_entries)
            .map_err(|_| ZipError::Corrupt("entry count out of range".into()))?;
        let mut entries = Vec::with_capacity(count.min(1024));
        let mut by_name = HashMap::new();
        for i in 0..count {
            let p46 = p
                .checked_add(46)
                .ok_or_else(|| ZipError::Corrupt("central directory offset overflow".into()))?;
            if p46 > data.len() || rd_u32(data, p) != Some(SIG_CENTRAL) {
                return Err(ZipError::Corrupt("bad central directory entry".into()));
            }
            let method = rd_u16(data, p + 10)
                .ok_or_else(|| ZipError::Corrupt("truncated central directory".into()))?;
            let crc = rd_u32(data, p + 16)
                .ok_or_else(|| ZipError::Corrupt("truncated central directory".into()))?;
            let mut csize = rd_u32(data, p + 20)
                .ok_or_else(|| ZipError::Corrupt("truncated central directory".into()))?
                as u64;
            let mut usize_ = rd_u32(data, p + 24)
                .ok_or_else(|| ZipError::Corrupt("truncated central directory".into()))?
                as u64;
            let mut lho = rd_u32(data, p + 42)
                .ok_or_else(|| ZipError::Corrupt("truncated central directory".into()))?
                as u64;
            let name_len = rd_u16(data, p + 28)
                .ok_or_else(|| ZipError::Corrupt("truncated central directory".into()))?
                as usize;
            let extra_len = rd_u16(data, p + 30)
                .ok_or_else(|| ZipError::Corrupt("truncated central directory".into()))?
                as usize;
            let comment_len = rd_u16(data, p + 32)
                .ok_or_else(|| ZipError::Corrupt("truncated central directory".into()))?
                as usize;
            let name_end = p46
                .checked_add(name_len)
                .ok_or_else(|| ZipError::Corrupt("central directory size overflow".into()))?;
            let extra_end = name_end
                .checked_add(extra_len)
                .ok_or_else(|| ZipError::Corrupt("central directory size overflow".into()))?;
            let comment_end = extra_end
                .checked_add(comment_len)
                .ok_or_else(|| ZipError::Corrupt("central directory size overflow".into()))?;
            if comment_end > data.len() {
                return Err(ZipError::Corrupt("truncated central directory".into()));
            }
            let name = String::from_utf8_lossy(&data[p46..name_end]).into_owned();
            // ZIP64 extra field (id 0x0001)
            let mut q = name_end;
            while q.checked_add(4).is_some_and(|end| end <= extra_end) {
                let fid = rd_u16(data, q).unwrap_or(0);
                let fsz = rd_u16(data, q + 2).unwrap_or(0) as usize;
                let fq = q + 4;
                let field_end = match fq.checked_add(fsz) {
                    Some(end) if end <= extra_end => end,
                    _ => return Err(ZipError::Corrupt("bad extra field length".into())),
                };
                if fid == 0x0001 {
                    let mut fp = fq;
                    if usize_ == 0xFFFF_FFFF {
                        if fp.checked_add(8).is_some_and(|end| end <= field_end) {
                            usize_ = rd_u64le(data, fp)
                                .ok_or_else(|| ZipError::Corrupt("bad zip64 field".into()))?;
                            fp += 8;
                        } else {
                            return Err(ZipError::Corrupt("truncated zip64 extra field".into()));
                        }
                    }
                    if csize == 0xFFFF_FFFF {
                        if fp.checked_add(8).is_some_and(|end| end <= field_end) {
                            csize = rd_u64le(data, fp)
                                .ok_or_else(|| ZipError::Corrupt("bad zip64 field".into()))?;
                            fp += 8;
                        } else {
                            return Err(ZipError::Corrupt("truncated zip64 extra field".into()));
                        }
                    }
                    if lho == 0xFFFF_FFFF {
                        if fp.checked_add(8).is_some_and(|end| end <= field_end) {
                            lho = rd_u64le(data, fp)
                                .ok_or_else(|| ZipError::Corrupt("bad zip64 field".into()))?;
                        } else {
                            return Err(ZipError::Corrupt("truncated zip64 extra field".into()));
                        }
                    }
                }
                q = field_end;
            }
            let is_dir = name.ends_with('/');
            if method != METHOD_STORED && method != METHOD_DEFLATE && !is_dir {
                return Err(ZipError::Unsupported(format!(
                    "entry {name}: compression method {method}"
                )));
            }
            by_name.insert(name.clone(), i);
            entries.push(ZipEntry {
                name,
                compressed_size: csize,
                uncompressed_size: usize_,
                method,
                crc,
                local_header_offset: lho,
                is_dir,
            });
            p = comment_end;
        }
        Ok(ZipArchive {
            data,
            entries,
            by_name,
        })
    }

    pub fn entries(&self) -> &[ZipEntry] {
        &self.entries
    }

    pub fn entry_names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.name.as_str()).collect()
    }

    pub fn find(&self, name: &str) -> Option<&ZipEntry> {
        self.by_name.get(name).map(|&i| &self.entries[i])
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>, ZipError> {
        let idx = self
            .by_name
            .get(name)
            .copied()
            .ok_or_else(|| ZipError::NotFound(name.to_string()))?;
        self.read_at(idx)
    }

    pub fn read_entry(&self, entry: &ZipEntry) -> Result<Vec<u8>, ZipError> {
        let idx = self
            .by_name
            .get(&entry.name)
            .copied()
            .ok_or_else(|| ZipError::NotFound(entry.name.clone()))?;
        self.read_at(idx)
    }

    fn read_at(&self, idx: usize) -> Result<Vec<u8>, ZipError> {
        let e = self
            .entries
            .get(idx)
            .ok_or_else(|| ZipError::NotFound(format!("index {idx}")))?;
        if e.is_dir {
            return Ok(Vec::new());
        }
        let lho = usize::try_from(e.local_header_offset).map_err(|_| {
            ZipError::Corrupt(format!("local header offset out of range for {}", e.name))
        })?;
        let lho_end = lho.checked_add(30).ok_or_else(|| {
            ZipError::Corrupt(format!("local header offset overflow for {}", e.name))
        })?;
        if lho_end > self.data.len() || rd_u32(self.data, lho) != Some(SIG_LOCAL) {
            return Err(ZipError::Corrupt(format!(
                "bad local header for {}",
                e.name
            )));
        }
        let name_len = rd_u16(self.data, lho + 26)
            .ok_or_else(|| ZipError::Corrupt(format!("bad local header for {}", e.name)))?
            as usize;
        let extra_len = rd_u16(self.data, lho + 28)
            .ok_or_else(|| ZipError::Corrupt(format!("bad local header for {}", e.name)))?
            as usize;
        let data_start = lho_end
            .checked_add(name_len)
            .and_then(|v| v.checked_add(extra_len))
            .ok_or_else(|| {
                ZipError::Corrupt(format!("local header size overflow for {}", e.name))
            })?;
        let csize = usize::try_from(e.compressed_size).map_err(|_| {
            ZipError::Corrupt(format!("compressed size out of range for {}", e.name))
        })?;
        let data_end = data_start
            .checked_add(csize)
            .ok_or_else(|| ZipError::Corrupt(format!("entry size overflow for {}", e.name)))?;
        if data_end > self.data.len() {
            return Err(ZipError::Corrupt(format!("truncated data for {}", e.name)));
        }
        let expected = usize::try_from(e.uncompressed_size).map_err(|_| {
            ZipError::Corrupt(format!("uncompressed size out of range for {}", e.name))
        })?;
        if expected > MAX_ENTRY_BYTES {
            return Err(ZipError::Unsupported(format!(
                "entry {}: uncompressed size {expected} exceeds limit",
                e.name
            )));
        }
        let raw = &self.data[data_start..data_end];
        let out = match e.method {
            METHOD_STORED => raw.to_vec(),
            METHOD_DEFLATE => inflate_bounded(raw, expected, expected)?.0,
            m => return Err(ZipError::Unsupported(format!("method {m} for {}", e.name))),
        };
        if out.len() as u64 != e.uncompressed_size {
            return Err(ZipError::Corrupt(format!(
                "size mismatch for {}: got {}, expected {}",
                e.name,
                out.len(),
                e.uncompressed_size
            )));
        }
        let crc = crc32(&out);
        if crc != e.crc {
            return Err(ZipError::Corrupt(format!(
                "crc mismatch for {}: got {crc:08x}, expected {:08x}",
                e.name, e.crc
            )));
        }
        Ok(out)
    }
}

fn find_eocd(data: &[u8]) -> Option<usize> {
    if data.len() < 22 {
        return None;
    }
    // The EOCD record is at least 22 bytes and its comment is at most 64 KiB.
    let min = data.len().saturating_sub(22 + 65_535);
    let mut fallback = None;
    let mut i = data.len() - 22;
    loop {
        if rd_u32(data, i) == Some(SIG_EOCD) {
            let comment_len = rd_u16(data, i + 20).unwrap_or(0) as usize;
            if i + 22 + comment_len == data.len() {
                return Some(i);
            }
            if fallback.is_none() {
                fallback = Some(i);
            }
        }
        if i == min {
            break;
        }
        i -= 1;
    }
    fallback
}

/// Writes ZIP archives with STORED entries (no compression). Enough for APKs
/// we assemble in tests, PNG assets, and round-trip tooling.
pub struct ZipWriter {
    out: Vec<u8>,
    central: Vec<u8>,
    count: u16,
    offsets: Vec<u32>,
}

impl Default for ZipWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl ZipWriter {
    pub fn new() -> Self {
        ZipWriter {
            out: Vec::new(),
            central: Vec::new(),
            count: 0,
            offsets: Vec::new(),
        }
    }

    pub fn add(&mut self, name: &str, data: &[u8]) {
        let crc = crc32(data);
        self.offsets.push(self.out.len() as u32);
        // local header
        self.out.extend_from_slice(&SIG_LOCAL.to_le_bytes());
        self.out.extend_from_slice(&[0x14, 0x00]); // version 2.0
        self.out.extend_from_slice(&[0x08, 0x00]); // flags: UTF-8 name
        self.out.extend_from_slice(&METHOD_STORED.to_le_bytes());
        self.out.extend_from_slice(&[0, 0]); // time
        self.out.extend_from_slice(&[0x21, 0]); // date 1980-01-01
        self.out.extend_from_slice(&crc.to_le_bytes());
        self.out
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.out
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.out
            .extend_from_slice(&(name.len() as u16).to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        self.out.extend_from_slice(name.as_bytes());
        self.out.extend_from_slice(data);

        // central record
        self.central.extend_from_slice(&SIG_CENTRAL.to_le_bytes());
        self.central.extend_from_slice(&[0x14, 0x00]); // version made by
        self.central.extend_from_slice(&[0x14, 0x00]); // version needed
        self.central.extend_from_slice(&[0x08, 0x00]); // flags
        self.central.extend_from_slice(&METHOD_STORED.to_le_bytes());
        self.central.extend_from_slice(&[0, 0, 0x21, 0]); // time+date
        self.central.extend_from_slice(&crc.to_le_bytes());
        self.central
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.central
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.central
            .extend_from_slice(&(name.len() as u16).to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes()); // extra
        self.central.extend_from_slice(&0u16.to_le_bytes()); // comment
        self.central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        self.central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        self.central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        self.central
            .extend_from_slice(&self.offsets[self.count as usize].to_le_bytes());
        self.central.extend_from_slice(name.as_bytes());
        self.count += 1;
    }

    pub fn finish(mut self) -> Vec<u8> {
        let cd_off = self.out.len() as u32;
        let cd_size = self.central.len() as u32;
        self.out.extend_from_slice(&self.central);
        self.out.extend_from_slice(&SIG_EOCD.to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes()); // disk
        self.out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
        self.out.extend_from_slice(&self.count.to_le_bytes());
        self.out.extend_from_slice(&self.count.to_le_bytes());
        self.out.extend_from_slice(&cd_size.to_le_bytes());
        self.out.extend_from_slice(&cd_off.to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_reader_roundtrip() {
        let mut w = ZipWriter::new();
        w.add("AndroidManifest.xml", b"\x03\x00\x0c\x00fake axml");
        w.add("classes.dex", &vec![0xABu8; 50_000]);
        w.add("res/x.txt", b"resource");
        let zip = w.finish();
        let ar = ZipArchive::open(&zip).unwrap();
        assert_eq!(
            ar.entry_names(),
            vec!["AndroidManifest.xml", "classes.dex", "res/x.txt"]
        );
        assert_eq!(ar.read("res/x.txt").unwrap(), b"resource");
        assert_eq!(ar.read("classes.dex").unwrap(), vec![0xABu8; 50_000]);
        assert!(matches!(ar.read("missing"), Err(ZipError::NotFound(_))));
    }

    fn smoke_apk() -> Option<std::path::PathBuf> {
        let candidates = [
            std::env::var_os("LITEBOX_SMOKE_APK").map(std::path::PathBuf::from),
            Some(
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../examples/smoke/build/smoke.apk"),
            ),
        ];
        candidates.into_iter().flatten().find(|p| p.is_file())
    }

    #[test]
    fn reads_real_apk_on_disk() {
        let Some(path) = smoke_apk() else {
            eprintln!("SKIP: smoke APK not built (examples/smoke/build.sh)");
            return;
        };
        let data = std::fs::read(&path).unwrap();
        let ar = ZipArchive::open(&data).unwrap();
        assert!(
            ar.find("classes.dex").is_some(),
            "real apk must have classes.dex"
        );
        assert!(ar.find("AndroidManifest.xml").is_some());
        let dex = ar.read("classes.dex").unwrap();
        assert_eq!(&dex[..3], b"dex");
    }

    #[test]
    fn inflate_consumed_position_is_correct() {
        // stored deflate block of 5 bytes wrapped manually
        let mut raw = vec![0x01, 0x05, 0x00, 0xFA, 0xFF];
        raw.extend_from_slice(b"12345");
        let (out, consumed) = crate::inflate::inflate(&raw, 5).unwrap();
        assert_eq!(out, b"12345");
        assert_eq!(consumed, raw.len());
    }

    #[test]
    fn malformed_archives_do_not_panic() {
        let mut w = ZipWriter::new();
        w.add("a.txt", b"hello world");
        w.add("b.bin", &[7u8; 4096]);
        let good = w.finish();
        // Every prefix of a valid archive must fail cleanly or open cleanly.
        for len in 0..good.len() {
            if let Ok(ar) = ZipArchive::open(&good[..len]) {
                for e in ar.entries() {
                    let _ = ar.read(&e.name);
                }
            }
        }
        // Corrupt every byte of the central directory / EOCD region.
        for idx in 0..good.len() {
            let mut copy = good.clone();
            copy[idx] = copy[idx].wrapping_add(0x5A);
            if let Ok(ar) = ZipArchive::open(&copy) {
                for e in ar.entries() {
                    let _ = ar.read(&e.name);
                }
            }
        }
        // Deterministic random fuzz with embedded ZIP signatures.
        let sigs: [&[u8]; 4] = [
            &SIG_LOCAL.to_le_bytes(),
            &SIG_CENTRAL.to_le_bytes(),
            &SIG_EOCD.to_le_bytes(),
            &SIG_EOCD64.to_le_bytes(),
        ];
        let mut state = 0xDEAD_BEEFu32;
        for iter in 0..3000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let len = (state as usize) % 400;
            let mut buf = vec![0u8; len];
            for b in &mut buf {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                *b = (state >> 16) as u8;
            }
            if len >= 8 && iter % 2 == 0 {
                let sig = sigs[iter % sigs.len()];
                let at = (state as usize) % (len - sig.len() + 1);
                buf[at..at + sig.len()].copy_from_slice(sig);
            }
            if let Ok(ar) = ZipArchive::open(&buf) {
                for e in ar.entries() {
                    let _ = ar.read(&e.name);
                }
            }
        }
        // Huge declared sizes / offsets must be rejected, not allocated.
        let mut bad = good.clone();
        let eocd = find_eocd(&bad).unwrap();
        bad[eocd + 16..eocd + 20].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        assert!(ZipArchive::open(&bad).is_err());
        let mut bad = good.clone();
        let eocd = find_eocd(&bad).unwrap();
        bad[eocd + 10..eocd + 12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let _ = ZipArchive::open(&bad);
    }
}
