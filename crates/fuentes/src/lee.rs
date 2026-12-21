//! Lecturas big-endian con comprobación.

pub fn u8_en(d: &[u8], i: usize) -> Option<u8> {
    d.get(i).copied()
}

pub fn u16_en(d: &[u8], i: usize) -> Option<u16> {
    let b = d.get(i..i.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

pub fn i16_en(d: &[u8], i: usize) -> Option<i16> {
    u16_en(d, i).map(|v| v as i16)
}

pub fn u32_en(d: &[u8], i: usize) -> Option<u32> {
    let b = d.get(i..i.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}
