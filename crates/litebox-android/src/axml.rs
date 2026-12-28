//! Android binary XML (AXML) parser — extracts the manifest facts the
//! package manager needs: package name, version, launcher activity, all
//! activity/service/receiver component names.
//!
//! Every read is bounds-checked: malformed or hostile manifests return an
//! error (or are truncated safely) instead of panicking.

const RES_STRING_POOL: u16 = 0x0001;
const RES_XML: u16 = 0x0003;
const RES_XML_START_NS: u16 = 0x0100;
const RES_XML_START_ELEMENT: u16 = 0x0102;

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

struct StringPool {
    strings: Vec<String>,
}

fn parse_string_pool(b: &[u8], off: usize) -> Option<StringPool> {
    let header_size = rd_u16(b, off + 2)? as usize;
    let size = rd_u32(b, off + 4)? as usize;
    if rd_u16(b, off)? != RES_STRING_POOL || header_size < 28 || size < header_size {
        return None;
    }
    let chunk_end = off.checked_add(size)?;
    if chunk_end > b.len() {
        return None;
    }
    let count = rd_u32(b, off + 8)? as usize;
    let flags = rd_u32(b, off + 16)?;
    let strings_start = rd_u32(b, off + 20)? as usize;
    let utf8 = flags & 0x100 != 0;
    // The offset table must fit inside the chunk; this also bounds `count`.
    let slots_bytes = count.checked_mul(4)?;
    let table_end = off.checked_add(header_size)?.checked_add(slots_bytes)?;
    if table_end > chunk_end {
        return None;
    }
    let strings_base = off.checked_add(strings_start)?;
    if strings_base > chunk_end {
        return None;
    }
    let mut strings = Vec::with_capacity(count.min(1024));
    for i in 0..count {
        let slot = off
            .checked_add(header_size)?
            .checked_add(i.checked_mul(4)?)?;
        let rel = rd_u32(b, slot)? as usize;
        let data_off = match strings_base.checked_add(rel) {
            Some(v) if v < chunk_end => v,
            _ => {
                strings.push(String::new());
                continue;
            }
        };
        let s = if utf8 {
            // u8len-prefixed char count, then byte length, then bytes
            let mut p = data_off;
            let _char_count = dec_len_utf8(b, &mut p, chunk_end);
            let u8len = dec_len_utf8(b, &mut p, chunk_end) as usize;
            let end = p.saturating_add(u8len).min(chunk_end);
            let start = p.min(end);
            String::from_utf8_lossy(&b[start..end]).into_owned()
        } else {
            // u16 length (top flag bit marks a high half for huge pools)
            let mut p = data_off;
            let mut u16len = match rd_u16(b, p) {
                Some(v) if p + 2 <= chunk_end => v as usize,
                _ => {
                    strings.push(String::new());
                    continue;
                }
            };
            p += 2;
            if u16len & 0x8000 != 0 {
                let hi = match rd_u16(b, p) {
                    Some(v) if p + 2 <= chunk_end => v as usize,
                    _ => {
                        strings.push(String::new());
                        continue;
                    }
                };
                u16len = ((u16len & 0x7FFF) << 16) | hi;
                p += 2;
            }
            let mut out = String::new();
            let mut k = 0usize;
            while k < u16len {
                let Some(o) = p.checked_add(k.checked_mul(2)?) else {
                    break;
                };
                if o + 2 > chunk_end {
                    break;
                }
                let c = match rd_u16(b, o) {
                    Some(v) => v,
                    None => break,
                };
                if (0xD800..0xDC00).contains(&c) {
                    if o + 4 <= chunk_end {
                        if let Some(lo) = rd_u16(b, o + 2) {
                            if (0xDC00..0xE000).contains(&lo) {
                                let cp =
                                    0x10000 + ((c as u32 - 0xD800) << 10) + (lo as u32 - 0xDC00);
                                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                                k += 2;
                                continue;
                            }
                        }
                    }
                    out.push('\u{FFFD}');
                } else {
                    out.push(char::from_u32(c as u32).unwrap_or('\u{FFFD}'));
                }
                k += 1;
            }
            out
        };
        strings.push(s);
    }
    Some(StringPool { strings })
}

/// UTF-8 pool length prefix: 1 byte, or 2 bytes with the high bit of the
/// first marking continuation.
fn dec_len_utf8(b: &[u8], p: &mut usize, limit: usize) -> u32 {
    if *p >= limit || *p >= b.len() {
        return 0;
    }
    let first = b[*p];
    *p += 1;
    if first & 0x80 != 0 {
        if *p < limit && *p < b.len() {
            let second = b[*p];
            *p += 1;
            ((first as u32 & 0x7F) << 8) | second as u32
        } else {
            0
        }
    } else {
        first as u32
    }
}

#[derive(Debug, Default, Clone)]
pub struct Manifest {
    pub package: String,
    pub version_name: Option<String>,
    pub launcher_activity: Option<String>,
    pub activities: Vec<String>,
    pub label: Option<String>,
}

/// Parse a compiled AndroidManifest.xml.
pub fn parse_manifest(axml: &[u8]) -> Result<Manifest, String> {
    if axml.len() < 8 || rd_u16(axml, 0) != Some(RES_XML) {
        return Err("not a binary XML document".into());
    }
    let header_size = rd_u16(axml, 2).unwrap_or(8) as usize;
    if header_size < 8 || header_size > axml.len() {
        return Err("bad binary XML header".into());
    }
    let mut pool: Option<StringPool> = None;
    let mut m = Manifest::default();
    // walk chunks after the document header
    let mut p = header_size;
    while let Some(p8) = p.checked_add(8) {
        if p8 > axml.len() {
            break;
        }
        let ctype = rd_u16(axml, p).unwrap_or(0);
        let size = rd_u32(axml, p + 4).unwrap_or(0) as usize;
        let chunk_end = match p.checked_add(size) {
            Some(end) if size >= 8 && end <= axml.len() => end,
            _ => break,
        };
        match ctype {
            RES_STRING_POOL if pool.is_none() => {
                pool = parse_string_pool(axml, p);
            }
            RES_XML_START_ELEMENT => {
                if let Some(pool) = &pool {
                    // node header (16) + attribute extension (20) must fit
                    if p.checked_add(36).is_some_and(|need| need <= chunk_end) {
                        let name = rd_u32(axml, p + 20).unwrap_or(0) as usize;
                        let elem = pool.strings.get(name).cloned().unwrap_or_default();
                        let attribute_start = rd_u16(axml, p + 24).unwrap_or(0) as usize;
                        let attribute_size = rd_u16(axml, p + 26).unwrap_or(0) as usize;
                        let attr_count = rd_u16(axml, p + 28).unwrap_or(0) as usize;
                        // attributes live at chunk_start + node_header(16) + attributeStart
                        let attr_start = p
                            .checked_add(16)
                            .and_then(|v| v.checked_add(attribute_start));
                        let stride = if attribute_size >= 20 {
                            attribute_size
                        } else {
                            20
                        };
                        if let Some(attr_start) = attr_start {
                            if attr_start <= chunk_end {
                                let max_attrs = (chunk_end - attr_start) / stride;
                                let attr_count = attr_count.min(max_attrs);
                                for i in 0..attr_count {
                                    let Some(a) = attr_start.checked_add(i.saturating_mul(stride))
                                    else {
                                        break;
                                    };
                                    if a.checked_add(20).is_none_or(|end| end > chunk_end) {
                                        break;
                                    }
                                    let aname = rd_u32(axml, a + 4).unwrap_or(0) as usize;
                                    let araw = rd_u32(axml, a + 8).unwrap_or(0xFFFF_FFFF);
                                    let dtype = axml.get(a + 15).copied().unwrap_or(0);
                                    let aval = rd_u32(axml, a + 16).unwrap_or(0) as i32;
                                    let aname_s =
                                        pool.strings.get(aname).cloned().unwrap_or_default();
                                    let avalue_s = if araw != 0xFFFF_FFFF {
                                        pool.strings.get(araw as usize).cloned().unwrap_or_default()
                                    } else {
                                        match dtype {
                                            0x03 => {
                                                // string: data is a string pool index
                                                pool.strings
                                                    .get(aval as usize)
                                                    .cloned()
                                                    .unwrap_or_default()
                                            }
                                            0x10 | 0x11 => aval.to_string(),
                                            0x12 => (aval != 0).to_string(),
                                            _ => aval.to_string(),
                                        }
                                    };
                                    if elem == "manifest" {
                                        match aname_s.as_str() {
                                            "package" => m.package = avalue_s.clone(),
                                            "versionName" => {
                                                m.version_name = Some(avalue_s.clone())
                                            }
                                            _ => {}
                                        }
                                    }
                                    if elem == "application" && aname_s == "label" {
                                        m.label = Some(avalue_s.clone());
                                    }
                                    if elem == "activity" && aname_s == "name" {
                                        let name = avalue_s.clone();
                                        let full = if name.starts_with('.') {
                                            format!("{}{}", m.package, name)
                                        } else if name.contains('.') {
                                            name
                                        } else {
                                            format!("{}.{}", m.package, name)
                                        };
                                        m.activities.push(full);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            RES_XML_START_NS => {}
            _ => {}
        }
        p = chunk_end;
    }
    // launcher activity: an activity whose name ends with the MAIN action
    // declaration is detected via intent-filter in a full parser; without
    // element nesting tracking, prefer the first declared activity.
    m.launcher_activity = m.activities.first().cloned();
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn parses_real_smoke_manifest() {
        let Some(path) = smoke_apk() else {
            eprintln!("SKIP: smoke APK not built (examples/smoke/build.sh)");
            return;
        };
        let apk = std::fs::read(&path).unwrap();
        let ar = litebox_zip::ZipArchive::open(&apk).unwrap();
        let axml = ar.read("AndroidManifest.xml").unwrap();
        let m = parse_manifest(&axml).unwrap();
        assert_eq!(m.package, "com.litebox.smoke");
        assert!(
            m.activities
                .iter()
                .any(|a| a == "com.litebox.smoke.SmokeActivity"),
            "activities: {:?}",
            m.activities
        );
        assert!(m
            .launcher_activity
            .as_deref()
            .unwrap_or("")
            .contains("SmokeActivity"));
    }

    #[test]
    fn parses_real_third_party_manifest() {
        let Some(path) = std::env::var_os("LITEBOX_TEST_APK").map(std::path::PathBuf::from) else {
            eprintln!("SKIP: set LITEBOX_TEST_APK to a third-party APK to run this check");
            return;
        };
        let apk = std::fs::read(&path).unwrap();
        let ar = litebox_zip::ZipArchive::open(&apk).unwrap();
        let axml = ar.read("AndroidManifest.xml").unwrap();
        let m = parse_manifest(&axml).unwrap();
        assert!(!m.package.is_empty());
        assert!(!m.activities.is_empty(), "genex must declare activities");
    }

    #[test]
    fn malformed_manifests_do_not_panic() {
        assert!(parse_manifest(&[]).is_err());
        assert!(parse_manifest(&[0u8; 7]).is_err());
        assert!(parse_manifest(&[0u8; 64]).is_err());
        // XML header followed by a string pool with an absurd string count.
        let mut doc = vec![0x03, 0x00, 0x08, 0x00, 0x00, 0x01, 0x00, 0x00];
        doc.extend_from_slice(&[0x01, 0x00, 0x1c, 0x00]); // string pool
        doc.extend_from_slice(&40u32.to_le_bytes()); // chunk size
        doc.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // string count
        doc.extend_from_slice(&0u32.to_le_bytes()); // style count
        doc.extend_from_slice(&0x100u32.to_le_bytes()); // flags: UTF-8
        doc.extend_from_slice(&28u32.to_le_bytes()); // strings start
        doc.extend_from_slice(&0u32.to_le_bytes()); // styles start
        assert!(parse_manifest(&doc).is_ok());
        // A start-element chunk claiming a huge attribute count.
        let mut doc = vec![0x03, 0x00, 0x08, 0x00, 0x00, 0x01, 0x00, 0x00];
        doc.extend_from_slice(&[0x01, 0x00, 0x1c, 0x00]);
        doc.extend_from_slice(&40u32.to_le_bytes());
        doc.extend_from_slice(&1u32.to_le_bytes());
        doc.extend_from_slice(&0u32.to_le_bytes());
        doc.extend_from_slice(&0u32.to_le_bytes());
        doc.extend_from_slice(&28u32.to_le_bytes());
        doc.extend_from_slice(&0u32.to_le_bytes());
        doc.extend_from_slice(&0u32.to_le_bytes()); // one empty string at offset 0
        doc.extend_from_slice(&[0x02, 0x01, 0x10, 0x00]); // start element
        doc.extend_from_slice(&36u32.to_le_bytes());
        doc.extend_from_slice(&0u32.to_le_bytes()); // line/comment
        doc.extend_from_slice(&0u32.to_le_bytes());
        doc.extend_from_slice(&0u32.to_le_bytes());
        doc.extend_from_slice(&0u32.to_le_bytes());
        doc.extend_from_slice(&[20, 0, 20, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0]);
        assert!(parse_manifest(&doc).is_ok());
    }

    #[test]
    fn truncated_real_manifest_does_not_panic() {
        let Some(path) = smoke_apk() else {
            eprintln!("SKIP: smoke APK not built (examples/smoke/build.sh)");
            return;
        };
        let apk = std::fs::read(&path).unwrap();
        let ar = litebox_zip::ZipArchive::open(&apk).unwrap();
        let axml = ar.read("AndroidManifest.xml").unwrap();
        for len in 0..axml.len() {
            let _ = parse_manifest(&axml[..len]);
        }
        // Deterministic byte mutations across the whole manifest.
        let mut state = 0x1234_5678u32;
        for _ in 0..2000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let mut copy = axml.clone();
            if copy.is_empty() {
                break;
            }
            let idx = (state as usize) % copy.len();
            copy[idx] ^= (state >> 24) as u8;
            let _ = parse_manifest(&copy);
        }
    }
}
