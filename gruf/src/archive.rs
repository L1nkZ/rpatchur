use std::io::Write;

use crate::{GrufError, Result};
use encoding_rs::WINDOWS_1252;

pub struct GenericFileEntry {
    pub offset: u64,
    // Note(LinkZ): u32 limited by the GRF and THOR file formats
    pub size: u32,
    pub size_compressed: u32,
}

/// Serializes string into a NULL-terminated list of win1252 chars and write it
/// into writer.
///
/// Used in GRF archives
pub fn serialize_as_win1252_cstr_into<W: Write>(mut writer: W, string: &str) -> Result<()> {
    let mut vec = serialize_to_win1252(string)?;
    vec.push(0); // NUL char terminator
    writer.write_all(vec.as_slice())?;
    Ok(())
}

/// Serializes string into a list of win1252 chars and write it into writer.
///
// Used in THOR archives
pub fn serialize_as_win1252_str_into<W: Write>(mut writer: W, string: &str) -> Result<()> {
    let vec = serialize_to_win1252(string)?;
    writer.write_all(vec.as_slice())?;
    Ok(())
}

pub fn serialize_to_win1252(string: &str) -> Result<Vec<u8>> {
    // encoding_rs replaces unmappable characters and reports it via
    // `had_errors`; treat that as a strict-encoding failure, as before.
    let (encoded, _encoding_used, had_errors) = WINDOWS_1252.encode(string);
    if had_errors {
        return Err(GrufError::serialization_error("Encoding failed"));
    }
    Ok(encoded.into_owned())
}

/// Decodes windows-1252 bytes into a String.
///
/// Used for file names stored in GRF/THOR archives.
pub(crate) fn string_from_win_1252(v: &[u8]) -> Result<String> {
    let (decoded, _encoding_used, had_errors) = WINDOWS_1252.decode(v);
    if had_errors {
        return Err(GrufError::parsing_error(
            "Failed to decode windows-1252 string",
        ));
    }
    Ok(decoded.into_owned())
}

// Minimal little-endian parsing helpers, replacing the old nom 5 macro
// parsers (the `named!`/`do_parse!` macros no longer exist in current nom,
// and nom 5 is flagged as future-incompatible by current rustc).
// Each helper consumes from the front of `input` and returns the remainder.

pub(crate) fn take_bytes<'a>(input: &'a [u8], count: usize) -> Result<(&'a [u8], &'a [u8])> {
    if input.len() < count {
        return Err(GrufError::parsing_error("Unexpected end of input"));
    }
    Ok((&input[count..], &input[..count]))
}

pub(crate) fn take_tag<'a>(input: &'a [u8], tag: &[u8]) -> Result<(&'a [u8], &'a [u8])> {
    let (rest, taken) = take_bytes(input, tag.len())?;
    if taken != tag {
        return Err(GrufError::parsing_error("Unexpected magic bytes"));
    }
    Ok((rest, taken))
}

pub(crate) fn le_u8(input: &[u8]) -> Result<(&[u8], u8)> {
    let (rest, bytes) = take_bytes(input, 1)?;
    Ok((rest, bytes[0]))
}

pub(crate) fn le_i16(input: &[u8]) -> Result<(&[u8], i16)> {
    let (rest, bytes) = take_bytes(input, 2)?;
    Ok((rest, i16::from_le_bytes(bytes.try_into().unwrap())))
}

pub(crate) fn le_i32(input: &[u8]) -> Result<(&[u8], i32)> {
    let (rest, bytes) = take_bytes(input, 4)?;
    Ok((rest, i32::from_le_bytes(bytes.try_into().unwrap())))
}

pub(crate) fn le_u32(input: &[u8]) -> Result<(&[u8], u32)> {
    let (rest, bytes) = take_bytes(input, 4)?;
    Ok((rest, u32::from_le_bytes(bytes.try_into().unwrap())))
}
