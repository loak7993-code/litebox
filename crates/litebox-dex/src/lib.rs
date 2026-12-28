//! DEX file parser (Dalvik Executable, versions 035-039).
//! Spec-complete for what the runtime needs: header, ids, class defs,
//! class data, code items, try/catch tables, static value arrays.
//!
//! Untrusted input is validated at every read: table ranges, string offsets,
//! code items and encoded values are bounds-checked and allocations are
//! capped, so malformed dex files return `DexError` instead of panicking.

mod strings;
mod values;

pub use strings::decode_mutf8;
pub use values::EncodedValue;

#[derive(Debug)]
pub struct DexError(pub String);

impl std::fmt::Display for DexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "dex error: {}", self.0)
    }
}
impl std::error::Error for DexError {}

fn derr<T>(msg: impl std::fmt::Display) -> Result<T, DexError> {
    Err(DexError(msg.to_string()))
}

pub const NO_INDEX: u32 = 0xFFFF_FFFF;

#[derive(Debug, Clone)]
pub struct DexHeader {
    pub magic: [u8; 8],
    pub checksum: u32,
    pub file_size: u32,
    pub map_off: u32,
    pub string_ids_size: u32,
    pub string_ids_off: u32,
    pub type_ids_size: u32,
    pub type_ids_off: u32,
    pub proto_ids_size: u32,
    pub proto_ids_off: u32,
    pub field_ids_size: u32,
    pub field_ids_off: u32,
    pub method_ids_size: u32,
    pub method_ids_off: u32,
    pub class_defs_size: u32,
    pub class_defs_off: u32,
}

#[derive(Debug, Clone)]
pub struct ProtoId {
    pub shorty_idx: u32,
    pub return_type_idx: u32,
    pub params: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct FieldId {
    pub class_idx: u16,
    pub type_idx: u16,
    pub name_idx: u32,
}

#[derive(Debug, Clone)]
pub struct MethodId {
    pub class_idx: u16,
    pub proto_idx: u16,
    pub name_idx: u32,
}

#[derive(Debug, Clone)]
pub struct EncodedField {
    pub field_idx: u32,
    pub access_flags: u32,
}

#[derive(Debug, Clone)]
pub struct EncodedMethod {
    pub method_idx: u32,
    pub access_flags: u32,
    pub code: Option<CodeItem>,
}

#[derive(Debug, Clone)]
pub struct ClassDef {
    pub class_idx: u32,
    pub access_flags: u32,
    pub superclass_idx: u32,
    pub interfaces: Vec<u32>,
    pub source_file: Option<u32>,
    pub static_fields: Vec<EncodedField>,
    pub instance_fields: Vec<EncodedField>,
    pub direct_methods: Vec<EncodedMethod>,
    pub virtual_methods: Vec<EncodedMethod>,
    pub static_values: Vec<EncodedValue>,
}

#[derive(Debug, Clone)]
pub struct TryItem {
    pub start_addr: u32,
    pub insn_count: u16,
    pub handler_off: u16,
}

#[derive(Debug, Clone)]
pub struct CatchHandler {
    pub typed: Vec<(u32, u32)>,
    pub catch_all: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct CodeItem {
    pub registers_size: u16,
    pub ins_size: u16,
    pub outs_size: u16,
    pub insns: Vec<u16>,
    pub tries: Vec<TryItem>,
    /// handlers keyed by handler_off from try items
    pub handler_map: Vec<(u16, usize)>,
    pub handlers: Vec<CatchHandler>,
}

#[derive(Debug)]
pub struct Dex {
    bytes: Vec<u8>,
    pub header: DexHeader,
    string_offsets: Vec<u32>,
    string_cache: Vec<std::sync::OnceLock<Result<Box<str>, String>>>,
    pub type_ids: Vec<u32>,
    pub protos: Vec<ProtoId>,
    pub field_ids: Vec<FieldId>,
    pub method_ids: Vec<MethodId>,
    pub class_defs: Vec<ClassDef>,
}

// Safe: string_cache mutates only through resize + slot set; concurrent readers
// may race on the same slot but always write identical decoded values.
unsafe impl Send for Dex {}
unsafe impl Sync for Dex {}

fn rd_u16(b: &[u8], off: usize) -> Result<u16, DexError> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| DexError("offset overflow".into()))?;
    let s = b
        .get(off..end)
        .ok_or_else(|| DexError("truncated dex".into()))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn rd_u32(b: &[u8], off: usize) -> Result<u32, DexError> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| DexError("offset overflow".into()))?;
    let s = b
        .get(off..end)
        .ok_or_else(|| DexError("truncated dex".into()))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Validate a `count`-element table of `elem`-byte records and return its
/// starting offset.
fn table_start(
    len: usize,
    off: usize,
    count: usize,
    elem: usize,
    what: &str,
) -> Result<usize, DexError> {
    let bytes = count
        .checked_mul(elem)
        .ok_or_else(|| DexError(format!("{what} size overflow")))?;
    let end = off
        .checked_add(bytes)
        .ok_or_else(|| DexError(format!("{what} offset overflow")))?;
    if end > len {
        return derr(format!("{what} out of range"));
    }
    Ok(off)
}

/// Read a `type_list` at `off`: u32 size followed by u16 type indices.
fn parse_type_list(bytes: &[u8], off: u32) -> Result<Vec<u32>, DexError> {
    if off == 0 {
        return Ok(Vec::new());
    }
    let off = off as usize;
    let size = rd_u32(bytes, off)? as usize;
    let base = off
        .checked_add(4)
        .ok_or_else(|| DexError("type_list offset overflow".into()))?;
    let base = table_start(bytes.len(), base, size, 2, "type_list")?;
    let mut out = Vec::with_capacity(size.min(1024));
    for j in 0..size {
        let p = base + j * 2;
        out.push(rd_u16(bytes, p)? as u32);
    }
    Ok(out)
}

impl Dex {
    pub fn parse(bytes: Vec<u8>) -> Result<Dex, DexError> {
        if bytes.len() < 0x70 {
            return derr("file too small to be a dex");
        }
        let magic: [u8; 8] = bytes[..8]
            .try_into()
            .map_err(|_| DexError("bad dex magic".into()))?;
        if &magic[..4] != b"dex\n" {
            return derr("bad dex magic");
        }
        let header = DexHeader {
            magic,
            checksum: rd_u32(&bytes, 8)?,
            file_size: rd_u32(&bytes, 32)?,
            map_off: rd_u32(&bytes, 52)?,
            string_ids_size: rd_u32(&bytes, 56)?,
            string_ids_off: rd_u32(&bytes, 60)?,
            type_ids_size: rd_u32(&bytes, 64)?,
            type_ids_off: rd_u32(&bytes, 68)?,
            proto_ids_size: rd_u32(&bytes, 72)?,
            proto_ids_off: rd_u32(&bytes, 76)?,
            field_ids_size: rd_u32(&bytes, 80)?,
            field_ids_off: rd_u32(&bytes, 84)?,
            method_ids_size: rd_u32(&bytes, 88)?,
            method_ids_off: rd_u32(&bytes, 92)?,
            class_defs_size: rd_u32(&bytes, 96)?,
            class_defs_off: rd_u32(&bytes, 100)?,
        };
        if header.file_size as usize > bytes.len().saturating_add(8) {
            return derr("header file_size exceeds input");
        }

        let string_base = table_start(
            bytes.len(),
            header.string_ids_off as usize,
            header.string_ids_size as usize,
            4,
            "string_ids",
        )?;
        let mut string_offsets = Vec::with_capacity((header.string_ids_size as usize).min(1024));
        for i in 0..header.string_ids_size as usize {
            let off = rd_u32(&bytes, string_base + i * 4)?;
            if off as usize >= bytes.len() {
                return derr(format!("string data offset {off} out of range"));
            }
            string_offsets.push(off);
        }

        let type_base = table_start(
            bytes.len(),
            header.type_ids_off as usize,
            header.type_ids_size as usize,
            4,
            "type_ids",
        )?;
        let mut type_ids = Vec::with_capacity((header.type_ids_size as usize).min(1024));
        for i in 0..header.type_ids_size as usize {
            type_ids.push(rd_u32(&bytes, type_base + i * 4)?);
        }

        let proto_base = table_start(
            bytes.len(),
            header.proto_ids_off as usize,
            header.proto_ids_size as usize,
            12,
            "proto_ids",
        )?;
        let mut protos = Vec::with_capacity((header.proto_ids_size as usize).min(1024));
        for i in 0..header.proto_ids_size as usize {
            let base = proto_base + i * 12;
            let shorty_idx = rd_u32(&bytes, base)?;
            let return_type_idx = rd_u32(&bytes, base + 4)?;
            let params_off = rd_u32(&bytes, base + 8)?;
            let params = parse_type_list(&bytes, params_off)?;
            protos.push(ProtoId {
                shorty_idx,
                return_type_idx,
                params,
            });
        }

        let field_base = table_start(
            bytes.len(),
            header.field_ids_off as usize,
            header.field_ids_size as usize,
            8,
            "field_ids",
        )?;
        let mut field_ids = Vec::with_capacity((header.field_ids_size as usize).min(1024));
        for i in 0..header.field_ids_size as usize {
            let base = field_base + i * 8;
            field_ids.push(FieldId {
                class_idx: rd_u16(&bytes, base)?,
                type_idx: rd_u16(&bytes, base + 2)?,
                name_idx: rd_u32(&bytes, base + 4)?,
            });
        }

        let method_base = table_start(
            bytes.len(),
            header.method_ids_off as usize,
            header.method_ids_size as usize,
            8,
            "method_ids",
        )?;
        let mut method_ids = Vec::with_capacity((header.method_ids_size as usize).min(1024));
        for i in 0..header.method_ids_size as usize {
            let base = method_base + i * 8;
            method_ids.push(MethodId {
                class_idx: rd_u16(&bytes, base)?,
                proto_idx: rd_u16(&bytes, base + 2)?,
                name_idx: rd_u32(&bytes, base + 4)?,
            });
        }

        let class_base = table_start(
            bytes.len(),
            header.class_defs_off as usize,
            header.class_defs_size as usize,
            32,
            "class_defs",
        )?;
        let mut class_defs = Vec::with_capacity((header.class_defs_size as usize).min(1024));
        for i in 0..header.class_defs_size as usize {
            let base = class_base + i * 32;
            let class_idx = rd_u32(&bytes, base)?;
            let access_flags = rd_u32(&bytes, base + 4)?;
            let superclass_idx = rd_u32(&bytes, base + 8)?;
            let interfaces_off = rd_u32(&bytes, base + 12)?;
            let source_file_idx = rd_u32(&bytes, base + 16)?;
            let class_data_off = rd_u32(&bytes, base + 24)?;
            let static_values_off = rd_u32(&bytes, base + 28)?;
            let interfaces = parse_type_list(&bytes, interfaces_off)?;
            let mut static_fields = Vec::new();
            let mut instance_fields = Vec::new();
            let mut direct_methods = Vec::new();
            let mut virtual_methods = Vec::new();
            if class_data_off != 0 {
                let mut p = class_data_off as usize;
                let static_count = read_uleb(&bytes, &mut p)? as usize;
                let instance_count = read_uleb(&bytes, &mut p)? as usize;
                let direct_count = read_uleb(&bytes, &mut p)? as usize;
                let virtual_count = read_uleb(&bytes, &mut p)? as usize;
                let mut idx = 0u32;
                for _ in 0..static_count {
                    idx = idx
                        .checked_add(read_uleb(&bytes, &mut p)?)
                        .ok_or_else(|| DexError("field index overflow".into()))?;
                    let flags = read_uleb(&bytes, &mut p)?;
                    static_fields.push(EncodedField {
                        field_idx: idx,
                        access_flags: flags,
                    });
                }
                idx = 0;
                for _ in 0..instance_count {
                    idx = idx
                        .checked_add(read_uleb(&bytes, &mut p)?)
                        .ok_or_else(|| DexError("field index overflow".into()))?;
                    let flags = read_uleb(&bytes, &mut p)?;
                    instance_fields.push(EncodedField {
                        field_idx: idx,
                        access_flags: flags,
                    });
                }
                idx = 0;
                for _ in 0..direct_count {
                    idx = idx
                        .checked_add(read_uleb(&bytes, &mut p)?)
                        .ok_or_else(|| DexError("method index overflow".into()))?;
                    let flags = read_uleb(&bytes, &mut p)?;
                    let code_off = read_uleb(&bytes, &mut p)?;
                    let code = if code_off == 0 {
                        None
                    } else {
                        Some(parse_code(&bytes, code_off as usize)?)
                    };
                    direct_methods.push(EncodedMethod {
                        method_idx: idx,
                        access_flags: flags,
                        code,
                    });
                }
                idx = 0;
                for _ in 0..virtual_count {
                    idx = idx
                        .checked_add(read_uleb(&bytes, &mut p)?)
                        .ok_or_else(|| DexError("method index overflow".into()))?;
                    let flags = read_uleb(&bytes, &mut p)?;
                    let code_off = read_uleb(&bytes, &mut p)?;
                    let code = if code_off == 0 {
                        None
                    } else {
                        Some(parse_code(&bytes, code_off as usize)?)
                    };
                    virtual_methods.push(EncodedMethod {
                        method_idx: idx,
                        access_flags: flags,
                        code,
                    });
                }
            }
            let mut static_values = Vec::new();
            if static_values_off != 0 {
                let mut p = static_values_off as usize;
                let (n, used) = uleb_checked(&bytes, p)?;
                p = p
                    .checked_add(used)
                    .filter(|&q| q <= bytes.len())
                    .ok_or_else(|| DexError("static values out of range".into()))?;
                for _ in 0..n {
                    let (v, used) = values::parse_encoded_value(&bytes, p)?;
                    static_values.push(v);
                    p = p
                        .checked_add(used)
                        .filter(|&q| q <= bytes.len())
                        .ok_or_else(|| DexError("static values out of range".into()))?;
                }
            }
            class_defs.push(ClassDef {
                class_idx,
                access_flags,
                superclass_idx,
                interfaces,
                source_file: if source_file_idx == NO_INDEX {
                    None
                } else {
                    Some(source_file_idx)
                },
                static_fields,
                instance_fields,
                direct_methods,
                virtual_methods,
                static_values,
            });
        }

        let cache = (0..string_offsets.len())
            .map(|_| std::sync::OnceLock::new())
            .collect();
        Ok(Dex {
            bytes,
            header,
            string_offsets,
            string_cache: cache,
            type_ids,
            protos,
            field_ids,
            method_ids,
            class_defs,
        })
    }

    pub fn strings_count(&self) -> u32 {
        self.header.string_ids_size
    }

    /// Decode string `idx` (cached). Malformed string data yields an error.
    pub fn string(&self, idx: u32) -> Result<&str, DexError> {
        if idx >= self.header.string_ids_size {
            return derr(format!("string idx {idx} out of range"));
        }
        let Some(slot) = self.string_cache.get(idx as usize) else {
            return derr(format!("string idx {idx} out of range"));
        };
        let decoded = slot.get_or_init(|| {
            let off = match self.string_offsets.get(idx as usize) {
                Some(v) => *v as usize,
                None => return Err("string offset missing".to_string()),
            };
            let (utf16_len, used) = match uleb_checked(&self.bytes, off) {
                Ok(v) => v,
                Err(e) => return Err(e.0),
            };
            let start = match off.checked_add(used).filter(|&q| q <= self.bytes.len()) {
                Some(v) => v,
                None => return Err("string data out of range".to_string()),
            };
            let raw = &self.bytes[start..];
            Ok(decode_mutf8(raw, utf16_len as usize).into_boxed_str())
        });
        match decoded {
            Ok(s) => Ok(s.as_ref()),
            Err(e) => Err(DexError(e.clone())),
        }
    }

    pub fn type_name(&self, idx: u32) -> Result<&str, DexError> {
        if idx == NO_INDEX {
            return Ok("");
        }
        if idx >= self.header.type_ids_size {
            return derr(format!("type idx {idx} out of range"));
        }
        let sidx = *self
            .type_ids
            .get(idx as usize)
            .ok_or_else(|| DexError(format!("type idx {idx} out of range")))?;
        self.string(sidx)
    }

    pub fn field_name(&self, idx: u32) -> Result<&str, DexError> {
        let f = self
            .field_ids
            .get(idx as usize)
            .ok_or_else(|| DexError(format!("field idx {idx} out of range")))?;
        self.string(f.name_idx)
    }

    pub fn method_name(&self, idx: u32) -> Result<&str, DexError> {
        let m = self
            .method_ids
            .get(idx as usize)
            .ok_or_else(|| DexError(format!("method idx {idx} out of range")))?;
        self.string(m.name_idx)
    }

    pub fn class_of_method(&self, idx: u32) -> Result<&str, DexError> {
        let m = self
            .method_ids
            .get(idx as usize)
            .ok_or_else(|| DexError(format!("method idx {idx} out of range")))?;
        self.type_name(m.class_idx as u32)
    }

    pub fn class_of_field(&self, idx: u32) -> Result<&str, DexError> {
        let f = self
            .field_ids
            .get(idx as usize)
            .ok_or_else(|| DexError(format!("field idx {idx} out of range")))?;
        self.type_name(f.class_idx as u32)
    }

    pub fn find_class(&self, descriptor: &str) -> Option<u32> {
        // linear scan is fine for the class counts in a single dex; a map of
        // decoded descriptors would cost more memory than it saves here.
        self.class_defs.iter().enumerate().find_map(|(i, cd)| {
            self.type_name(cd.class_idx)
                .ok()
                .filter(|n| *n == descriptor)
                .map(|_| i as u32)
        })
    }

    /// All class descriptors in definition order.
    pub fn class_names(&self) -> Vec<String> {
        self.class_defs
            .iter()
            .filter_map(|c| self.type_name(c.class_idx).ok().map(|s| s.to_string()))
            .collect()
    }

    pub fn proto_of(&self, method_idx: u32) -> Option<&ProtoId> {
        let m = self.method_ids.get(method_idx as usize)?;
        self.protos.get(m.proto_idx as usize)
    }
}

fn uleb_checked(bytes: &[u8], pos: usize) -> Result<(u32, usize), DexError> {
    let mut p = pos;
    let mut result: u32 = 0;
    let mut shift = 0u32;
    let mut count = 0usize;
    loop {
        let b = *bytes
            .get(p)
            .ok_or_else(|| DexError("truncated uleb128".into()))?;
        p += 1;
        count += 1;
        if count > 5 {
            return derr("uleb128 too long");
        }
        result |= ((b & 0x7F) as u32) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            return derr("uleb128 overflow");
        }
    }
    Ok((result, count))
}

fn read_uleb(bytes: &[u8], p: &mut usize) -> Result<u32, DexError> {
    let (v, n) = uleb_checked(bytes, *p)?;
    *p = p
        .checked_add(n)
        .ok_or_else(|| DexError("uleb128 position overflow".into()))?;
    Ok(v)
}

fn sleb_checked(bytes: &[u8], pos: usize) -> Result<(i32, usize), DexError> {
    let mut p = pos;
    let mut result: i32 = 0;
    let mut shift = 0u32;
    let mut count = 0usize;
    loop {
        let b = *bytes
            .get(p)
            .ok_or_else(|| DexError("truncated sleb128".into()))?;
        p += 1;
        count += 1;
        if count > 5 {
            return derr("sleb128 too long");
        }
        result |= (((b & 0x7F) as u32) << shift) as i32;
        shift += 7;
        if b & 0x80 == 0 {
            if shift < 32 && (b & 0x40) != 0 {
                result |= (-1i32) << shift;
            }
            break;
        }
        if shift > 35 {
            return derr("sleb128 overflow");
        }
    }
    Ok((result, count))
}

fn parse_code(bytes: &[u8], off: usize) -> Result<CodeItem, DexError> {
    let header_end = off
        .checked_add(16)
        .ok_or_else(|| DexError("code item offset overflow".into()))?;
    if header_end > bytes.len() {
        return derr("code item out of range");
    }
    let registers_size = rd_u16(bytes, off)?;
    let ins_size = rd_u16(bytes, off + 2)?;
    let outs_size = rd_u16(bytes, off + 4)?;
    let tries_size = rd_u16(bytes, off + 6)?;
    let insns_size = rd_u32(bytes, off + 12)? as usize;
    let insns_off = header_end;
    let insns_bytes = insns_size
        .checked_mul(2)
        .ok_or_else(|| DexError("insns size overflow".into()))?;
    let insns_end = insns_off
        .checked_add(insns_bytes)
        .ok_or_else(|| DexError("insns offset overflow".into()))?;
    if insns_end > bytes.len() {
        return derr("insns out of range");
    }
    let mut insns = Vec::with_capacity(insns_size.min(1024));
    for i in 0..insns_size {
        insns.push(rd_u16(bytes, insns_off + i * 2)?);
    }
    let mut tries = Vec::new();
    let mut handler_map = Vec::new();
    let mut handlers = Vec::new();
    if tries_size > 0 {
        let mut t = insns_end;
        if insns_size % 2 == 1 {
            t = t
                .checked_add(2)
                .ok_or_else(|| DexError("try offset overflow".into()))?;
        }
        for _ in 0..tries_size {
            let tend = t
                .checked_add(8)
                .ok_or_else(|| DexError("try offset overflow".into()))?;
            if tend > bytes.len() {
                return derr("try item out of range");
            }
            tries.push(TryItem {
                start_addr: rd_u32(bytes, t)?,
                insn_count: rd_u16(bytes, t + 4)?,
                handler_off: rd_u16(bytes, t + 6)?,
            });
            t = tend;
        }
        // encoded_catch_handler_list
        let list_start = t;
        let (n, used) = uleb_checked(bytes, list_start)?;
        let mut hp = list_start
            .checked_add(used)
            .ok_or_else(|| DexError("handler list offset overflow".into()))?;
        for i in 0..n {
            let off_in_list = u16::try_from(hp - list_start)
                .map_err(|_| DexError("catch handler list too large".into()))?;
            let (sz, used) = sleb_checked(bytes, hp)?;
            hp = hp
                .checked_add(used)
                .ok_or_else(|| DexError("handler offset overflow".into()))?;
            let count = sz.unsigned_abs() as usize;
            let mut typed = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                let ty = read_uleb(bytes, &mut hp)?;
                let addr = read_uleb(bytes, &mut hp)?;
                typed.push((ty, addr));
            }
            let catch_all = if sz <= 0 {
                Some(read_uleb(bytes, &mut hp)?)
            } else {
                None
            };
            handler_map.push((off_in_list, i as usize));
            handlers.push(CatchHandler { typed, catch_all });
        }
    }
    Ok(CodeItem {
        registers_size,
        ins_size,
        outs_size,
        insns,
        tries,
        handler_map,
        handlers,
    })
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

    fn real_dex_bytes() -> Option<Vec<u8>> {
        let path = smoke_apk()?;
        let apk = std::fs::read(path).ok()?;
        let ar = litebox_zip::ZipArchive::open(&apk).ok()?;
        ar.read("classes.dex").ok()
    }

    #[test]
    fn parses_real_dex() {
        let Some(bytes) = real_dex_bytes() else {
            eprintln!("SKIP: smoke APK not built (examples/smoke/build.sh)");
            return;
        };
        let dex = Dex::parse(bytes).unwrap();
        assert!(dex.header.magic.starts_with(b"dex\n"));
        assert!(!dex.class_defs.is_empty());
        let names = dex.class_names();
        assert!(
            names
                .iter()
                .any(|n| n.starts_with("Lcom/") || n.starts_with("L")),
            "classes: {names:?}"
        );
        // every class must have a resolvable name
        for cd in &dex.class_defs {
            let n = dex.type_name(cd.class_idx).unwrap();
            assert!(n.starts_with('L') && n.ends_with(';'), "descriptor: {n}");
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(Dex::parse(vec![0; 128]).is_err());
        assert!(Dex::parse(vec![b'd', b'e', b'x', b'\n', 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn malformed_dex_never_panics() {
        // Header with valid magic but hostile section tables.
        let mut base = vec![0u8; 0x70];
        base[..8].copy_from_slice(b"dex\n035\0");
        assert!(Dex::parse(base.clone()).is_ok());
        let put = |buf: &mut Vec<u8>, off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        // Huge counts/offsets in every table.
        for off in [56usize, 60, 64, 68, 72, 76, 80, 84, 88, 92, 96, 100] {
            let mut b = base.clone();
            put(&mut b, off, 0xFFFF_FFFF);
            let _ = Dex::parse(b);
        }
        // Random mutations of a valid real dex (if built) plus synthetic noise.
        let mut seeds: Vec<Vec<u8>> = vec![base.clone()];
        if let Some(real) = real_dex_bytes() {
            seeds.push(real);
        }
        let mut state = 0xA5A5_1234u32;
        for seed in &seeds {
            for _ in 0..600 {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let mut copy = seed.clone();
                let mutations = 1 + (state as usize % 8);
                for _ in 0..mutations {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    let idx = (state as usize) % copy.len();
                    copy[idx] = (state >> 24) as u8;
                }
                if let Ok(dex) = Dex::parse(copy) {
                    for i in 0..dex.header.string_ids_size.min(64) {
                        let _ = dex.string(i);
                    }
                    for i in 0..dex.header.type_ids_size.min(64) {
                        let _ = dex.type_name(i);
                    }
                    for i in 0..dex.header.method_ids_size.min(64) {
                        let _ = dex.method_name(i);
                        let _ = dex.proto_of(i);
                    }
                    let _ = dex.class_names();
                }
            }
        }
    }
}
