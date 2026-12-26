//! Minimal MaxMind DB (.mmdb) reader used for optional peer country lookup,
//! plus the built-in DB-IP country database. Supports IPv4 and IPv6 lookups, 24/28/32-bit records, and
//! the pointer/string/map/array/uint types found in country databases.
//! All reads are bounds-checked and resource-budgeted; malformed databases
//! fail at open time or return `None` from lookups.

use std::fmt;
use std::io::Read;
use std::net::{IpAddr, Ipv6Addr};
use std::path::Path;

/// DB-IP "IP to Country Lite", gzipped. CC BY 4.0, https://db-ip.com; the
/// credit is shown in Settings. `tools/update-geoip.ps1` fetches a newer one.
const BUNDLED_GZ: &[u8] = include_bytes!("../assets/dbip-country-lite.mmdb.gz");
const METADATA_MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";
const METADATA_SCAN: usize = 128 * 1024;
const MAX_DB_SIZE: usize = 256 * 1024 * 1024;
const MAX_DEPTH: u32 = 512;
const MAX_VALUES: u32 = 65_536;
const MAX_STR_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeoIpError {
    Io(String),
    Invalid(String),
    Unsupported(String),
}

impl fmt::Display for GeoIpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GeoIpError::Io(e) => write!(f, "geoip io error: {e}"),
            GeoIpError::Invalid(e) => write!(f, "invalid mmdb: {e}"),
            GeoIpError::Unsupported(e) => write!(f, "unsupported mmdb: {e}"),
        }
    }
}

impl std::error::Error for GeoIpError {}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    String(String),
    Uint(u128),
    Map(Vec<(String, Value)>),
    Array(Vec<Value>),
    Bytes,
    Bool(bool),
    Float(f64),
}

impl Value {
    fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Uint(n) => Some(*n as u64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GeoIp {
    data: Vec<u8>,
    node_count: u32,
    record_size: u16,
    ip_version: u16,
    tree_size: usize,
    data_start: usize,
    ipv4_root: Option<u32>,
}

/// Per-decode resource budget: bounds nesting, value count, and copied bytes
/// so a crafted data section cannot cause exponential work or allocation.
struct Budget {
    values: u32,
    bytes: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            values: MAX_VALUES,
            bytes: MAX_STR_BYTES,
        }
    }
    fn charge_value(&mut self, n: u32) -> Option<()> {
        self.values = self.values.checked_sub(n)?;
        Some(())
    }
    fn charge_bytes(&mut self, n: usize) -> Option<()> {
        self.bytes = self.bytes.checked_sub(n)?;
        Some(())
    }
}

fn be_u16(bytes: &[u8], pos: usize) -> Option<usize> {
    let b = bytes.get(pos..pos + 2)?;
    Some(usize::from(u16::from_be_bytes([b[0], b[1]])))
}

fn be_u24(bytes: &[u8], pos: usize) -> Option<usize> {
    let b = bytes.get(pos..pos + 3)?;
    Some((usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2]))
}

/// Decode one value at `*pos` in a section whose start is `base` (pointer
/// targets are relative to `base`). Advances `*pos` past the encoded value.
fn decode(
    bytes: &[u8],
    base: usize,
    pos: &mut usize,
    depth: u32,
    budget: &mut Budget,
) -> Option<Value> {
    if depth > MAX_DEPTH {
        return None;
    }
    let start = *pos;
    let ctrl = *bytes.get(start)?;
    let type_bits = ctrl >> 5;

    if type_bits == 1 {
        // Pointer: 001SSVVV. Size 0..2 use VVV as high bits; size 3 has a
        // 32-bit offset in the following four bytes.
        let size = (ctrl >> 3) & 0x03;
        let v = usize::from(ctrl & 0x07);
        // Size 0..2 add a base offset so each encoding starts where the
        // previous one ends: 0, 2048, and 526336 (per the MMDB spec).
        let (target, used) = match size {
            0 => (usize::from(*bytes.get(start + 1)?) | (v << 8), 1),
            1 => {
                let raw = be_u16(bytes, start + 1)? | (v << 16);
                (raw.checked_add(2048)?, 2)
            }
            2 => {
                let raw = (usize::from(*bytes.get(start + 1)?) << 16)
                    | (usize::from(*bytes.get(start + 2)?) << 8)
                    | usize::from(*bytes.get(start + 3)?)
                    | (v << 24);
                (raw.checked_add(526_336)?, 3)
            }
            _ => (
                u32::from_be_bytes(bytes.get(start + 1..start + 5)?.try_into().ok()?) as usize,
                4,
            ),
        };
        *pos = start + 1 + used;
        // Pointer offsets larger than usize are impossible on 32-bit targets,
        // so the arithmetic above already bounds them.
        let mut target_pos = base.checked_add(target)?;
        return decode(bytes, base, &mut target_pos, depth + 1, budget);
    }

    budget.charge_value(1)?;
    let mut p = start + 1;
    let ty = if type_bits == 0 {
        7 + usize::from(*bytes.get(p)?)
    } else {
        usize::from(type_bits)
    };
    if type_bits == 0 {
        p += 1;
    }
    let mut size = usize::from(ctrl & 0x1f);
    if size >= 29 {
        let extra = match size {
            29 => 1,
            30 => 2,
            _ => 3,
        };
        let raw = match extra {
            1 => usize::from(*bytes.get(p)?),
            2 => be_u16(bytes, p)?,
            _ => be_u24(bytes, p)?,
        };
        size = match size {
            29 => 29 + raw,
            30 => 285 + raw,
            _ => 65_821 + raw,
        };
        p += extra;
    }

    let value = match ty {
        2 => {
            let s = bytes.get(p..p.checked_add(size)?)?;
            budget.charge_bytes(size)?;
            p += size;
            Value::String(String::from_utf8_lossy(s).into_owned())
        }
        3 => {
            let b = bytes.get(p..p.checked_add(8)?)?;
            p += 8;
            Value::Float(f64::from_be_bytes(b.try_into().ok()?))
        }
        4 => {
            bytes.get(p..p.checked_add(size)?)?;
            budget.charge_bytes(size)?;
            p += size;
            Value::Bytes
        }
        5 | 6 | 9 | 10 => {
            if size > 16 {
                return None;
            }
            let b = bytes.get(p..p.checked_add(size)?)?;
            p += size;
            let mut n: u128 = 0;
            for byte in b {
                n = (n << 8) | u128::from(*byte);
            }
            Value::Uint(n)
        }
        7 => {
            // Real maps are tiny; a cap keeps the duplicate-key check cheap
            // on hostile input.
            if size > 1024 {
                return None;
            }
            // Reserve for the declared pair count up front so a hostile
            // length cannot drive a large allocation before budget checks.
            let pairs = u32::try_from(size).ok()?;
            budget.charge_value(pairs.checked_mul(2)?)?;
            let mut entries: Vec<(String, Value)> = Vec::with_capacity(size.min(64));
            for _ in 0..size {
                let key = decode(bytes, base, &mut p, depth + 1, budget)?;
                let val = decode(bytes, base, &mut p, depth + 1, budget)?;
                let key = match key {
                    Value::String(s) => s,
                    _ => return None,
                };
                if entries.iter().any(|(k, _)| k == &key) {
                    return None;
                }
                entries.push((key, val));
            }
            Value::Map(entries)
        }
        8 => {
            if size > 4 {
                return None;
            }
            let b = bytes.get(p..p.checked_add(size)?)?;
            p += size;
            let mut n: i32 = if size == 4 && b[0] & 0x80 != 0 { -1 } else { 0 };
            for byte in b {
                n = (n << 8) | i32::from(*byte);
            }
            Value::Uint(n as u32 as u128)
        }
        11 => {
            let count = u32::try_from(size).ok()?;
            budget.charge_value(count)?;
            let mut items = Vec::with_capacity(size.min(64));
            for _ in 0..size {
                items.push(decode(bytes, base, &mut p, depth + 1, budget)?);
            }
            Value::Array(items)
        }
        14 => {
            if size > 1 {
                return None;
            }
            Value::Bool(size != 0)
        }
        15 => {
            let b = bytes.get(p..p.checked_add(4)?)?;
            p += 4;
            Value::Float(f64::from(f32::from_be_bytes(b.try_into().ok()?)))
        }
        _ => return None,
    };
    *pos = p;
    Some(value)
}

fn decode_at(bytes: &[u8], base: usize, start: usize) -> Option<Value> {
    let mut pos = start;
    let mut budget = Budget::new();
    decode(bytes, base, &mut pos, 0, &mut budget)
}

struct Metadata {
    node_count: u32,
    record_size: u16,
    ip_version: u16,
    tree_size: usize,
    data_start: usize,
}

fn parse_metadata(bytes: &[u8]) -> Result<Metadata, GeoIpError> {
    let scan_start = bytes.len().saturating_sub(METADATA_SCAN);
    let marker_pos = bytes[scan_start..]
        .windows(METADATA_MARKER.len())
        .rposition(|w| w == METADATA_MARKER)
        .map(|p| scan_start + p + METADATA_MARKER.len())
        .ok_or_else(|| GeoIpError::Invalid("metadata marker not found".to_owned()))?;
    let meta = decode_at(bytes, marker_pos, marker_pos)
        .ok_or_else(|| GeoIpError::Invalid("metadata decode failed".to_owned()))?;
    let node_count = meta
        .get("node_count")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| GeoIpError::Invalid("missing node_count".to_owned()))?;
    let record_size = meta
        .get("record_size")
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok())
        .ok_or_else(|| GeoIpError::Invalid("missing record_size".to_owned()))?;
    let ip_version = meta
        .get("ip_version")
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok())
        .ok_or_else(|| GeoIpError::Invalid("missing ip_version".to_owned()))?;
    if !matches!(record_size, 24 | 28 | 32) {
        return Err(GeoIpError::Unsupported(format!(
            "record size {record_size}"
        )));
    }
    if !matches!(ip_version, 4 | 6) {
        return Err(GeoIpError::Unsupported(format!("ip version {ip_version}")));
    }
    if let Some(major) = meta
        .get("binary_format_major_version")
        .and_then(Value::as_u64)
    {
        if major != 2 {
            return Err(GeoIpError::Unsupported(format!(
                "binary format major {major}"
            )));
        }
    }
    let node_bytes = usize::from(record_size) / 4;
    let tree_size = usize::try_from(node_count)
        .ok()
        .and_then(|n| n.checked_mul(node_bytes))
        .ok_or_else(|| GeoIpError::Invalid("tree size overflow".to_owned()))?;
    let data_start = tree_size
        .checked_add(16)
        .ok_or_else(|| GeoIpError::Invalid("data offset overflow".to_owned()))?;
    if data_start > bytes.len() {
        return Err(GeoIpError::Invalid("tree exceeds file size".to_owned()));
    }
    if bytes[tree_size..data_start].iter().any(|b| *b != 0) {
        return Err(GeoIpError::Invalid(
            "data section separator is not zero".to_owned(),
        ));
    }
    Ok(Metadata {
        node_count,
        record_size,
        ip_version,
        tree_size,
        data_start,
    })
}

impl GeoIp {
    /// The database that ships inside the program.
    pub fn bundled() -> Result<Self, GeoIpError> {
        let mut data = Vec::new();
        flate2::read::GzDecoder::new(BUNDLED_GZ)
            .take(MAX_DB_SIZE as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| GeoIpError::Io(e.to_string()))?;
        Self::from_bytes(data)
    }

    /// The user's own file when `path` names one, else the built-in database.
    /// A file that cannot be read also falls back to the built-in one, and
    /// its error comes back so it can be reported.
    pub fn load(path: &str) -> (Result<Self, GeoIpError>, Option<GeoIpError>) {
        let path = path.trim();
        if path.is_empty() {
            return (Self::bundled(), None);
        }
        match Self::open(Path::new(path)) {
            Ok(db) => (Ok(db), None),
            Err(e) => (Self::bundled(), Some(e)),
        }
    }

    pub fn open(path: &Path) -> Result<Self, GeoIpError> {
        let meta = std::fs::metadata(path).map_err(|e| GeoIpError::Io(e.to_string()))?;
        if !meta.is_file() {
            return Err(GeoIpError::Io("not a regular file".to_owned()));
        }
        if meta.len() > MAX_DB_SIZE as u64 {
            return Err(GeoIpError::Io("database too large".to_owned()));
        }
        let data = std::fs::read(path).map_err(|e| GeoIpError::Io(e.to_string()))?;
        Self::from_bytes(data)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self, GeoIpError> {
        if data.len() > MAX_DB_SIZE {
            return Err(GeoIpError::Io("database too large".to_owned()));
        }
        let meta = parse_metadata(&data)?;
        let mut db = GeoIp {
            data,
            node_count: meta.node_count,
            record_size: meta.record_size,
            ip_version: meta.ip_version,
            tree_size: meta.tree_size,
            data_start: meta.data_start,
            ipv4_root: None,
        };
        if db.ip_version == 6 {
            // IPv4 addresses live under ::/96. Traverse 96 zero bits; the
            // result is usable as a node only if every step stayed a node.
            let mut node = 0u32;
            let mut ok = true;
            for _ in 0..96 {
                match db.raw_record(node, 0) {
                    Some(next) if next < db.node_count => node = next,
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                db.ipv4_root = Some(node);
            }
        }
        Ok(db)
    }

    fn node_bytes(&self) -> usize {
        usize::from(self.record_size) / 4
    }

    /// Raw record value for `node` and branch `bit` (0 left, 1 right).
    fn raw_record(&self, node: u32, bit: usize) -> Option<u32> {
        if node >= self.node_count {
            return None;
        }
        let base = usize::try_from(node).ok()?.checked_mul(self.node_bytes())?;
        let b = self.data.get(base..base + self.node_bytes())?;
        match (self.record_size, bit) {
            (24, 0) => Some((u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2])),
            (24, 1) => Some((u32::from(b[3]) << 16) | (u32::from(b[4]) << 8) | u32::from(b[5])),
            (28, 0) => Some(
                (u32::from(b[3] >> 4) << 24)
                    | (u32::from(b[0]) << 16)
                    | (u32::from(b[1]) << 8)
                    | u32::from(b[2]),
            ),
            (28, 1) => Some(
                (u32::from(b[3] & 0x0f) << 24)
                    | (u32::from(b[4]) << 16)
                    | (u32::from(b[5]) << 8)
                    | u32::from(b[6]),
            ),
            (32, 0) => Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]])),
            (32, 1) => Some(u32::from_be_bytes([b[4], b[5], b[6], b[7]])),
            _ => None,
        }
    }

    /// Walk up to `bits` bits of `addr` from `start_node`; returns the file
    /// offset of the data record the path ends at.
    fn find_data_offset(&self, mut node: u32, addr: u128, bits: u32) -> Option<usize> {
        for i in 0..bits {
            let bit = ((addr >> (bits - 1 - i)) & 1) as usize;
            let value = self.raw_record(node, bit)?;
            if value < self.node_count {
                node = value;
                continue;
            }
            if value == self.node_count {
                return None;
            }
            // Offset in file = tree_size + (record_value - node_count).
            let rel = usize::try_from(value - self.node_count).ok()?;
            return self.tree_size.checked_add(rel);
        }
        None
    }

    fn lookup_value(&self, ip: IpAddr) -> Option<Value> {
        let offset = match ip {
            IpAddr::V4(a) => match self.ip_version {
                4 => self.find_data_offset(0, u128::from(u32::from(a)), 32),
                _ => {
                    if let Some(root) = self.ipv4_root {
                        self.find_data_offset(root, u128::from(u32::from(a)), 32)
                    } else {
                        // Fall back to the IPv4-mapped IPv6 alias.
                        let mapped =
                            Ipv6Addr::from(0xffff_0000_0000u128 | u128::from(u32::from(a)));
                        self.find_data_offset(0, u128::from(mapped), 128)
                    }
                }
            },
            IpAddr::V6(a) => {
                if self.ip_version != 6 {
                    return None;
                }
                self.find_data_offset(0, u128::from(a), 128)
            }
        }?;
        if offset < self.data_start || offset >= self.data.len() {
            return None;
        }
        decode_at(&self.data, self.data_start, offset)
    }

    /// ISO country code (for example "US") for `ip`, if the database has one.
    pub fn country_code(&self, ip: IpAddr) -> Option<String> {
        let value = self.lookup_value(ip)?;
        for key in ["country", "registered_country"] {
            if let Some(code) = value
                .get(key)
                .and_then(|c| c.get("iso_code"))
                .and_then(Value::as_str)
            {
                if !code.is_empty()
                    && code.len() == 2
                    && code.bytes().all(|b| b.is_ascii_alphabetic())
                {
                    return Some(code.to_ascii_uppercase());
                }
            }
        }
        None
    }
}

/// Convenience: map an address to a country code with `db` disabled when
/// `None`.
pub fn country_for(db: Option<&GeoIp>, ip: IpAddr) -> Option<String> {
    db.and_then(|db| db.country_code(ip))
}

/// Used by the UI helper for peer address strings ("ip:port").
pub fn parse_peer_ip(addr: &str) -> Option<IpAddr> {
    if let Ok(sock) = addr.parse::<std::net::SocketAddr>() {
        return Some(sock.ip());
    }
    addr.parse::<IpAddr>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc_str(s: &str) -> Vec<u8> {
        let b = s.as_bytes();
        assert!(b.len() < 29);
        let mut out = vec![(2 << 5) | b.len() as u8];
        out.extend_from_slice(b);
        out
    }

    fn enc_u16(n: u16) -> Vec<u8> {
        let b = n.to_be_bytes();
        vec![(5 << 5) | 2, b[0], b[1]]
    }

    fn enc_u32(n: u32) -> Vec<u8> {
        let b = n.to_be_bytes();
        let mut out = vec![(6 << 5) | 4];
        out.extend_from_slice(&b);
        out
    }

    fn enc_map(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![(7 << 5) | entries.len() as u8];
        for (k, v) in entries {
            out.extend(enc_str(k));
            out.extend(v.iter().copied());
        }
        out
    }

    fn meta(ip_version: u16, node_count: u32, record_size: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(METADATA_MARKER);
        bytes.extend(enc_map(&[
            ("binary_format_major_version", enc_u16(2)),
            ("binary_format_minor_version", enc_u16(0)),
            ("database_type", enc_str("Test")),
            ("ip_version", enc_u16(ip_version)),
            ("node_count", enc_u32(node_count)),
            ("record_size", enc_u16(record_size)),
        ]));
        bytes
    }

    fn country_data(code: &str) -> Vec<u8> {
        enc_map(&[("country", enc_map(&[("iso_code", enc_str(code))]))])
    }

    fn push24(bytes: &mut Vec<u8>, v: u32) {
        bytes.push((v >> 16) as u8);
        bytes.push((v >> 8) as u8);
        bytes.push(v as u8);
    }

    fn synthetic_24() -> Vec<u8> {
        // node_count=2: node 0 branches to node 1, node 1 records point at
        // data offset 0 (record value = node_count + 16 = 18).
        let mut bytes = Vec::new();
        push24(&mut bytes, 1);
        push24(&mut bytes, 1);
        push24(&mut bytes, 18);
        push24(&mut bytes, 18);
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend(country_data("SE"));
        bytes.extend(meta(4, 2, 24));
        bytes
    }

    #[test]
    fn reads_country_from_synthetic_database() {
        let db = GeoIp::from_bytes(synthetic_24()).unwrap();
        assert_eq!(
            db.country_code("1.2.3.4".parse().unwrap()).as_deref(),
            Some("SE")
        );
        assert_eq!(db.country_code("2001:db8::1".parse().unwrap()), None);
    }

    #[test]
    fn supports_28_and_32_bit_records() {
        // 28-bit layout: | 23..0 | 27..24 | 27..24 | 23..0 | -> 7 bytes.
        // node 0 left=1, right=1; node 1 left=18, right=18.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0, 0, 1, 0x00, 0, 0, 1]);
        bytes.extend_from_slice(&[0, 0, 18, 0x00, 0, 0, 18]);
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend(country_data("DE"));
        bytes.extend(meta(4, 2, 28));
        let db = GeoIp::from_bytes(bytes).unwrap();
        assert_eq!(
            db.country_code("8.8.8.8".parse().unwrap()).as_deref(),
            Some("DE")
        );

        // 32-bit: node 0 (left=1, right=1), node 1 (left=18, right=18).
        let mut bytes = Vec::new();
        for v in [1u32, 1, 18, 18] {
            bytes.extend_from_slice(&v.to_be_bytes());
        }
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend(country_data("JP"));
        bytes.extend(meta(4, 2, 32));
        let db = GeoIp::from_bytes(bytes).unwrap();
        assert_eq!(
            db.country_code("9.9.9.9".parse().unwrap()).as_deref(),
            Some("JP")
        );
    }

    #[test]
    fn follows_pointers_in_data_section() {
        // Data section: item 0 is a map whose "country" value lives later
        // (offset 40 from data start) and is referenced by a 1-byte pointer.
        let mut data = Vec::new();
        let nested = enc_map(&[("iso_code", enc_str("FR"))]);
        // Build map with a pointer value: {"country": <pointer to offset P>}
        let map_len = 1 + enc_str("country").len() + 2;
        let ptr_target = map_len;
        let ptr_ctrl = (1 << 5) | ((ptr_target >> 8) as u8 & 0x07);
        let ptr = [ptr_ctrl, (ptr_target & 0xff) as u8];
        data.push((7 << 5) | 1);
        data.extend(enc_str("country"));
        data.extend_from_slice(&ptr);
        assert_eq!(data.len(), ptr_target);
        data.extend_from_slice(&nested);

        // node_count = 1 (node 0): both branches point at data offset 0 -> value 1 + 16 = 17.
        let mut bytes = Vec::new();
        push24(&mut bytes, 17);
        push24(&mut bytes, 17);
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend_from_slice(&data);
        bytes.extend(meta(4, 1, 24));
        let db = GeoIp::from_bytes(bytes).unwrap();
        assert_eq!(
            db.country_code("10.1.2.3".parse().unwrap()).as_deref(),
            Some("FR")
        );
    }

    #[test]
    fn ipv6_database_handles_ipv4_subtree() {
        // v6 tree with node_count=2. Root: left=1, right=node_count (miss).
        // Node 1: both records data offset 0 (value 2+16=18). IPv4 traversal
        // of 96 zero bits walks 0->1 and then stays at node 1? Node 1 left=18
        // is data, so ipv4_root is None and lookup falls back to ::ffff:a.b.c.d
        // which also walks into node 1 right=18 (data). Either path finds it.
        let mut bytes = Vec::new();
        push24(&mut bytes, 1);
        push24(&mut bytes, 2);
        push24(&mut bytes, 18);
        push24(&mut bytes, 18);
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend(country_data("NL"));
        bytes.extend(meta(6, 2, 24));
        let db = GeoIp::from_bytes(bytes).unwrap();
        assert_eq!(
            db.country_code("1.2.3.4".parse().unwrap()).as_deref(),
            Some("NL")
        );
        assert_eq!(
            db.country_code("2001:db8::1".parse().unwrap()).as_deref(),
            Some("NL")
        );
    }

    #[test]
    fn rejects_truncated_and_garbage_databases() {
        for len in 0..synthetic_24().len() {
            let mut bytes = synthetic_24();
            bytes.truncate(len);
            assert!(GeoIp::from_bytes(bytes).is_err(), "len {len}");
        }
        let random: Vec<u8> = (0..4096u32)
            .map(|i| (i as u8).wrapping_mul(37).wrapping_add(11))
            .collect();
        assert!(GeoIp::from_bytes(random).is_err());
    }

    #[test]
    fn pointer_cycles_do_not_loop_forever() {
        // Data item at offset 0 is a pointer back to offset 0: ctrl 0x20
        // (001_00_000 = pointer, size 0, V=0), next byte 0 => offset 0.
        let data = vec![0x20u8, 0];
        let mut bytes = Vec::new();
        push24(&mut bytes, 17);
        push24(&mut bytes, 17);
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend_from_slice(&data);
        bytes.extend(meta(4, 1, 24));
        let db = GeoIp::from_bytes(bytes).unwrap();
        assert_eq!(db.country_code("1.1.1.1".parse().unwrap()), None);
    }

    #[test]
    fn peer_ip_parsing() {
        assert_eq!(
            parse_peer_ip("1.2.3.4:6881"),
            Some("1.2.3.4".parse().unwrap())
        );
        assert_eq!(
            parse_peer_ip("[2001:db8::1]:6881"),
            Some("2001:db8::1".parse().unwrap())
        );
        assert_eq!(parse_peer_ip("garbage"), None);
    }
}
