//! Locate the link extension without asking Git to open a live shared index.
//! Git still interprets entries and applies the base's deletion/replacement maps.
use std::io;

fn truncated() -> io::Error {
    io::Error::other("invalid Git index framing")
}

fn take<'a>(bytes: &mut &'a [u8], size: usize) -> io::Result<&'a [u8]> {
    let (field, rest) = bytes.split_at_checked(size).ok_or_else(truncated)?;
    *bytes = rest;
    Ok(field)
}

fn u32_field(bytes: &mut &[u8]) -> io::Result<u32> {
    Ok(u32::from_be_bytes(take(bytes, 4)?.try_into().unwrap()))
}

pub(super) fn shared_base(index: &[u8], hash_bytes: usize) -> io::Result<Option<String>> {
    let content_length = index.len().checked_sub(hash_bytes).ok_or_else(truncated)?;
    let mut data = &index[..content_length];
    if take(&mut data, 4)? != b"DIRC" {
        return Err(truncated());
    }
    let version = u32_field(&mut data)?;
    if !(2..=4).contains(&version) {
        return Err(io::Error::other("unsupported Git index version"));
    }
    // gitformat-index: ten 32-bit stat fields, the object ID, flags and
    // pathname. V4 adds a prefix-removal varint and drops V2/V3 alignment.
    let entries = u32_field(&mut data)?;
    for _ in 0..entries {
        let start = data.len();
        take(&mut data, 40 + hash_bytes)?;
        let flags = u16::from_be_bytes(take(&mut data, 2)?.try_into().unwrap());
        if flags & 0x4000 != 0 {
            if version == 2 {
                return Err(truncated());
            }
            take(&mut data, 2)?;
        }
        if version == 4 {
            let end = data
                .iter()
                .position(|byte| byte & 0x80 == 0)
                .ok_or_else(truncated)?;
            take(&mut data, end + 1)?;
        }
        let nul = data
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(truncated)?;
        take(&mut data, nul + 1)?;
        if version < 4 {
            let size = start - data.len();
            take(&mut data, size.next_multiple_of(8) - size)?;
        }
    }
    while !data.is_empty() {
        let signature = take(&mut data, 4)?;
        let size = u32_field(&mut data)? as usize;
        let payload = take(&mut data, size)?;
        if signature == b"link" {
            let oid = payload.get(..hash_bytes).ok_or_else(truncated)?;
            return Ok(oid.iter().any(|&byte| byte != 0).then(|| hex::encode(oid)));
        }
    }
    Ok(None)
}
