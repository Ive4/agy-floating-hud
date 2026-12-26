use std::collections::HashMap;

use chrono::{DateTime, Utc};

/// Decoded read-only Protobuf wire value (varint or length-delimited bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

pub type ProtoMap<'a> = HashMap<u32, Vec<ProtoValue<'a>>>;

/// Reads a single unsigned base-128 varint starting at `*offset`.
pub fn read_varint(data: &[u8], offset: &mut usize) -> Option<u64> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    let count = data.len();
    for _ in 0..10 {
        if *offset >= count {
            return None;
        }
        let b = data[*offset];
        *offset += 1;
        if shift == 63 && b > 1 {
            return None;
        }
        result |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

/// Decodes raw Protobuf wire bytes into a map from field number to encountered values.
///
/// Mirrors `ProtoWire.decode` in `AgyFloatingHud.swift`: stops gracefully on malformed
/// or unknown wire types and returns all fields parsed up to that point.
pub fn decode(data: &[u8]) -> ProtoMap<'_> {
    let mut out: ProtoMap<'_> = HashMap::new();
    let mut pos: usize = 0;
    let n = data.len();

    while pos < n {
        let Some(key) = read_varint(data, &mut pos) else {
            break;
        };
        let field_num_u64 = key >> 3;
        let wire_type = (key & 0x07) as u8;
        if field_num_u64 == 0 || field_num_u64 > u64::from(u32::MAX) {
            break;
        }
        let field_num = field_num_u64 as u32;

        match wire_type {
            0 => {
                let Some(v) = read_varint(data, &mut pos) else {
                    return out;
                };
                out.entry(field_num)
                    .or_default()
                    .push(ProtoValue::Varint(v));
            }
            2 => {
                let Some(len_u) = read_varint(data, &mut pos) else {
                    return out;
                };
                let Ok(len) = usize::try_from(len_u) else {
                    return out;
                };
                let Some(end) = pos.checked_add(len) else {
                    return out;
                };
                if end > n {
                    return out;
                }
                let sub = &data[pos..end];
                pos = end;
                out.entry(field_num)
                    .or_default()
                    .push(ProtoValue::Bytes(sub));
            }
            1 => {
                let Some(end) = pos.checked_add(8) else {
                    return out;
                };
                if end > n {
                    return out;
                }
                pos = end;
            }
            5 => {
                let Some(end) = pos.checked_add(4) else {
                    return out;
                };
                if end > n {
                    return out;
                }
                pos = end;
            }
            _ => return out,
        }
    }

    out
}

pub fn last_bytes<'a>(map: &ProtoMap<'a>, field: u32) -> Option<&'a [u8]> {
    let arr = map.get(&field)?;
    for item in arr.iter().rev() {
        if let ProtoValue::Bytes(d) = item {
            return Some(*d);
        }
    }
    None
}

pub fn all_bytes<'a>(map: &ProtoMap<'a>, field: u32) -> Vec<&'a [u8]> {
    let Some(arr) = map.get(&field) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| match item {
            ProtoValue::Bytes(d) => Some(*d),
            ProtoValue::Varint(_) => None,
        })
        .collect()
}

pub fn last_string(map: &ProtoMap<'_>, field: u32) -> String {
    let Some(d) = last_bytes(map, field) else {
        return String::new();
    };
    if d.is_empty() {
        return String::new();
    }
    String::from_utf8_lossy(d).trim().to_string()
}

pub fn last_int(map: &ProtoMap<'_>, field: u32) -> Option<i64> {
    let arr = map.get(&field)?;
    for item in arr.iter().rev() {
        if let ProtoValue::Varint(v) = item {
            return Some(*v as i64);
        }
    }
    None
}

/// Parses a `google.protobuf.Timestamp` message (`field 1 = seconds`, `field 2 = nanos`).
pub fn parse_timestamp(raw: Option<&[u8]>) -> Option<DateTime<Utc>> {
    let raw = raw?;
    if raw.is_empty() {
        return None;
    }
    let f = decode(raw);
    let secs = last_int(&f, 1)?;
    if secs <= 1_600_000_000 || secs >= 2_500_000_000 {
        return None;
    }
    let nanos = last_int(&f, 2).unwrap_or(0).clamp(0, 999_999_999) as u32;
    DateTime::from_timestamp(secs, nanos)
}

/// Minimal Protobuf wire encoders used by unit & integration tests to construct synthetic blobs.
#[cfg(test)]
pub mod test_encode {
    pub fn write_varint(buf: &mut Vec<u8>, mut val: u64) {
        loop {
            let mut byte = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if val == 0 {
                break;
            }
        }
    }

    pub fn write_varint_field(buf: &mut Vec<u8>, field: u32, val: u64) {
        write_varint(buf, u64::from(field) << 3);
        write_varint(buf, val);
    }

    pub fn write_bytes_field(buf: &mut Vec<u8>, field: u32, bytes: &[u8]) {
        write_varint(buf, (u64::from(field) << 3) | 2);
        write_varint(buf, bytes.len() as u64);
        buf.extend_from_slice(bytes);
    }

    pub fn write_string_field(buf: &mut Vec<u8>, field: u32, s: &str) {
        write_bytes_field(buf, field, s.as_bytes());
    }

    pub fn encode_timestamp(secs: i64, nanos: i32) -> Vec<u8> {
        let mut buf = Vec::new();
        write_varint_field(&mut buf, 1, secs as u64);
        if nanos != 0 {
            write_varint_field(&mut buf, 2, nanos as u64);
        }
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::test_encode::*;
    use super::*;

    #[test]
    fn varint_roundtrip_and_invalid_handling() {
        for &val in &[0u64, 1, 127, 128, 300, 16_384, u32::MAX as u64, u64::MAX] {
            let mut buf = Vec::new();
            write_varint(&mut buf, val);
            let mut off = 0;
            assert_eq!(read_varint(&buf, &mut off), Some(val));
            assert_eq!(off, buf.len());
        }

        // Truncated varint
        let mut off = 0;
        assert_eq!(read_varint(&[0x80, 0x80], &mut off), None);

        // Overflow on 10th byte (> 1)
        let bad = [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02];
        let mut off2 = 0;
        assert_eq!(read_varint(&bad, &mut off2), None);
    }

    #[test]
    fn decode_nested_repeated_fixed_and_timestamp() {
        let mut nested = Vec::new();
        write_string_field(&mut nested, 2, "  worker-role  ");

        let ts_bytes = encode_timestamp(1_766_700_123, 456_000_000);

        let mut msg = Vec::new();
        write_varint_field(&mut msg, 1, 42);
        write_string_field(&mut msg, 5, "parent-1");
        write_bytes_field(&mut msg, 7, b"call-a");
        write_bytes_field(&mut msg, 7, b"call-b");
        write_bytes_field(&mut msg, 8, &nested);
        write_bytes_field(&mut msg, 9, &ts_bytes);
        // Fixed64 (field 10, wire type 1) + Fixed32 (field 11, wire type 5)
        write_varint(&mut msg, (10 << 3) | 1);
        msg.extend_from_slice(&[0u8; 8]);
        write_varint(&mut msg, (11 << 3) | 5);
        msg.extend_from_slice(&[0u8; 4]);
        write_string_field(&mut msg, 12, "after-fixed");

        let map = decode(&msg);
        assert_eq!(last_int(&map, 1), Some(42));
        assert_eq!(last_string(&map, 5), "parent-1");
        assert_eq!(
            all_bytes(&map, 7),
            vec![b"call-a".as_slice(), b"call-b".as_slice()]
        );
        assert_eq!(last_bytes(&map, 7), Some(b"call-b".as_slice()));
        assert_eq!(last_string(&map, 12), "after-fixed");

        let inner = decode(last_bytes(&map, 8).unwrap());
        assert_eq!(last_string(&inner, 2), "worker-role");

        let parsed_ts = parse_timestamp(last_bytes(&map, 9)).unwrap();
        assert_eq!(parsed_ts.timestamp(), 1_766_700_123);
        assert_eq!(parsed_ts.timestamp_subsec_nanos(), 456_000_000);

        // Out-of-range timestamp rejected
        let old_ts = encode_timestamp(1_000_000, 0);
        assert_eq!(parse_timestamp(Some(&old_ts)), None);
    }
}
