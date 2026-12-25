use std::boxed::Box;
use std::collections::HashMap;
use std::convert::TryInto;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::str;

use crate::archive::{le_i32, le_u32, le_u8, string_from_win_1252, take_bytes, take_tag};
use crate::grf::crypto::{decrypt_file_content, decrypt_file_name};
use crate::{GrufError, Result};
use flate2::read::ZlibDecoder;

pub const GRF_HEADER_MAGIC: &str = "Master of Magic\0";
// Packed structs' sizes in bytes
pub const GRF_HEADER_SIZE: usize = GRF_HEADER_MAGIC.len() + 0x1E;
const GRF_TABLE_INFO2_SIZE: usize = 2 * std::mem::size_of::<u32>();

#[derive(Debug)]
pub struct GrfArchive {
    obj: Box<File>,
    container: GrfContainer,
}

impl GrfArchive {
    /// Create a new archive with the underlying object as the reader.
    pub fn open<P: AsRef<Path>>(grf_path: P) -> Result<Self> {
        let mut file = File::open(grf_path)?;
        let mut grf_header_buf = [0; GRF_HEADER_SIZE];
        file.read_exact(&mut grf_header_buf)?;
        let (parser_output, grf_header) = parse_grf_header(&grf_header_buf)
            .map_err(|_| GrufError::parsing_error("Failed to parse archive (header)"))?;

        match grf_header.version_major {
            2 => {
                let mut table_info_buf = [0; GRF_TABLE_INFO2_SIZE];
                file.seek(SeekFrom::Start(
                    GRF_HEADER_SIZE as u64 + grf_header.file_table_offset,
                ))?;
                file.read_exact(&mut table_info_buf)?;
                let (_parser_output, grf_table_info) = parse_grf_table_info_200(&table_info_buf)
                    .map_err(|_| {
                        GrufError::parsing_error("Failed to parse archive (table info)")
                    })?;
                if grf_table_info.table_size_compressed == 0 || grf_table_info.table_size == 0 {
                    return Ok(Self {
                        obj: Box::new(file),
                        container: GrfContainer {
                            header: grf_header,
                            table_info: GrfTableInfo::Compressed(grf_table_info),
                            entries: HashMap::new(),
                        },
                    });
                }
                // Decompress the table with zlib
                let mut compressed_table: Vec<u8> =
                    Vec::with_capacity(grf_table_info.table_size_compressed);
                let mut file_chunk = file.by_ref().take(compressed_table.capacity() as u64);
                file_chunk.read_to_end(&mut compressed_table)?;
                let mut decoder = ZlibDecoder::new(compressed_table.as_slice());
                let mut decompressed_table = vec![];
                let _decompressed_size =
                    decoder.read_to_end(&mut decompressed_table).map_err(|e| {
                        GrufError::ParsingError(format!("Failed to decompress file table: {}", e))
                    })?;
                // Parse entries
                let (_output, entries) = parse_grf_file_entries_200(
                    decompressed_table.as_slice(),
                    grf_header.file_count,
                )
                .map_err(|_| GrufError::parsing_error("Failed to parse file table"))?;
                Ok(Self {
                    obj: Box::new(file),
                    container: GrfContainer {
                        header: grf_header,
                        table_info: GrfTableInfo::Compressed(grf_table_info),
                        entries,
                    },
                })
            }
            1 => {
                // Only versions 1.1, 1.2 and 1.3 are supported
                if grf_header.version_minor < 1 || grf_header.version_minor > 3 {
                    return Err(GrufError::parsing_error("Unsupported archive version"));
                }
                let table_size = parser_output.len();
                if table_size == 0 {
                    return Ok(Self {
                        obj: Box::new(file),
                        container: GrfContainer {
                            header: grf_header,
                            table_info: GrfTableInfo::Uncompressed(GrfTableInfo1 { table_size }),
                            entries: HashMap::new(),
                        },
                    });
                }
                // Parse entries
                let (_parser_output, entries) = parse_grf_file_entries_101(
                    &parser_output[grf_header.file_table_offset as usize..],
                    grf_header.file_count,
                )
                .map_err(|_| GrufError::parsing_error("Failed to parse file table"))?;

                Ok(Self {
                    obj: Box::new(file),
                    container: GrfContainer {
                        header: grf_header,
                        table_info: GrfTableInfo::Uncompressed(GrfTableInfo1 { table_size }),
                        entries,
                    },
                })
            }
            _ => Err(GrufError::parsing_error("Unsupported archive version")),
        }
    }

    pub fn file_count(&self) -> usize {
        self.container.header.file_count
    }

    pub fn version_major(&self) -> u32 {
        self.container.header.version_major
    }

    pub fn version_minor(&self) -> u32 {
        self.container.header.version_minor
    }

    pub fn get_entry_raw_data<S: AsRef<str> + Hash>(&mut self, file_path: S) -> Result<Vec<u8>> {
        let file_entry = self
            .get_file_entry(file_path)
            .ok_or(GrufError::EntryNotFound)?
            .clone();
        if file_entry.size == 0 {
            return Ok(vec![]);
        }

        self.obj.seek(SeekFrom::Start(file_entry.offset))?;
        let mut content: Vec<u8> = Vec::with_capacity(file_entry.size_compressed_aligned);
        let mut file_chunk = self.obj.by_ref().take(content.capacity() as u64);
        file_chunk.read_to_end(&mut content)?;
        Ok(content)
    }

    pub fn read_file_content<S: AsRef<str> + Hash>(&mut self, file_path: S) -> Result<Vec<u8>> {
        let file_entry = self
            .get_file_entry(file_path)
            .ok_or(GrufError::EntryNotFound)?
            .clone();
        if file_entry.size == 0 {
            return Ok(vec![]);
        }

        self.obj.seek(SeekFrom::Start(file_entry.offset))?;
        let mut content: Vec<u8> = Vec::with_capacity(file_entry.size_compressed_aligned);
        let mut file_chunk = self.obj.by_ref().take(content.capacity() as u64);
        file_chunk.read_to_end(&mut content)?;
        match file_entry.encryption {
            GrfFileEncryption::Unencrypted => {}
            GrfFileEncryption::Encrypted(cycle) => {
                decrypt_file_content(&mut content, cycle);
            }
        }
        // Decompress the content with zlib
        let mut decoder = ZlibDecoder::new(content.as_slice());
        let mut decompressed_content = Vec::new();
        let decompressed_size = decoder.read_to_end(&mut decompressed_content)?;
        if decompressed_size != file_entry.size {
            return Err(GrufError::parsing_error(
                "Decompressed content is not as expected",
            ));
        }
        Ok(decompressed_content)
    }

    pub fn contains_file<S: AsRef<str> + Hash>(&self, file_path: S) -> bool {
        self.container.entries.contains_key(file_path.as_ref())
    }

    pub fn get_file_entry<S: AsRef<str> + Hash>(&self, file_path: S) -> Option<&GrfFileEntry> {
        self.container.entries.get(file_path.as_ref())
    }

    pub fn get_entries(&self) -> impl Iterator<Item = &'_ GrfFileEntry> {
        self.container.entries.values()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct GrfContainer {
    pub header: GrfHeader,
    pub table_info: GrfTableInfo,
    pub entries: HashMap<String, GrfFileEntry>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct GrfHeader {
    pub key: [u8; 14],
    pub file_table_offset: u64,
    pub seed: i32,
    pub file_count: usize,
    pub version_major: u32,
    pub version_minor: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum GrfTableInfo {
    Uncompressed(GrfTableInfo1),
    Compressed(GrfTableInfo2),
}

#[derive(Debug, PartialEq, Eq)]
struct GrfTableInfo1 {
    pub table_size: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct GrfTableInfo2 {
    pub table_size_compressed: usize,
    pub table_size: usize,
}

#[derive(Debug, Clone, Eq)]
pub struct GrfFileEntry {
    pub relative_path: String,
    pub size_compressed: usize,
    pub size_compressed_aligned: usize,
    pub size: usize,
    pub entry_type: u8,
    pub offset: u64,
    pub encryption: GrfFileEncryption,
}

impl Hash for GrfFileEntry {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.relative_path.hash(state);
    }
}

impl PartialEq for GrfFileEntry {
    fn eq(&self, other: &GrfFileEntry) -> bool {
        self.relative_path == other.relative_path
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrfFileEncryption {
    Unencrypted,
    Encrypted(usize), // Contains the cycle as usize
}

fn parse_grf_header(input: &[u8]) -> Result<(&[u8], GrfHeader)> {
    let (input, _magic) = take_tag(input, GRF_HEADER_MAGIC.as_bytes())?;
    let (input, key) = take_bytes(input, 14)?;
    let (input, file_table_offset) = le_u32(input)?;
    let (input, seed) = le_i32(input)?;
    let (input, v_files_count) = le_i32(input)?;
    let (input, version) = le_u32(input)?;
    Ok((
        input,
        GrfHeader {
            key: key.try_into().unwrap(),
            file_table_offset: file_table_offset as u64,
            seed,
            file_count: (v_files_count - seed - 7) as usize,
            version_major: (version >> 8) & 0xFF,
            version_minor: version & 0xFF,
        },
    ))
}

fn parse_grf_table_info_200(input: &[u8]) -> Result<(&[u8], GrfTableInfo2)> {
    let (input, table_size_compressed) = le_u32(input)?;
    let (input, table_size) = le_u32(input)?;
    Ok((
        input,
        GrfTableInfo2 {
            table_size_compressed: table_size_compressed as usize,
            table_size: table_size as usize,
        },
    ))
}

fn determine_file_encryption_101(file_name: &str, size_compressed: usize) -> GrfFileEncryption {
    const SPECIAL_EXTENSIONS: [&str; 4] = [".gnd", ".gat", ".act", ".str"];
    let file_name_len = file_name.len();
    if file_name_len < 4 {
        return GrfFileEncryption::Encrypted(0);
    }
    let file_extension = &file_name[file_name_len - 4..];
    match SPECIAL_EXTENSIONS.iter().position(|&r| r == file_extension) {
        Some(_) => GrfFileEncryption::Encrypted(0),
        None => GrfFileEncryption::Encrypted(digit_count(size_compressed)),
    }
}

/// Counts digits naively
fn digit_count(n: usize) -> usize {
    let mut result = 1;
    let mut acc = 10;
    loop {
        if n < acc {
            break;
        }
        acc *= 10;
        result += 1;
    }

    result
}

// Parses a file table entry for GRF 1.1, 1.2 and 1.3
fn parse_grf_file_entry_101(input: &[u8]) -> Result<(&[u8], GrfFileEntry)> {
    let (input, path_size_padded) = le_u32(input)?;
    let (input, _null_chars) = take_bytes(input, 2)?;
    let name_size = (path_size_padded as usize)
        .checked_sub(6)
        .ok_or_else(|| GrufError::parsing_error("Invalid GRF 1.x file name size"))?;
    let (input, obfuscated_name) = take_bytes(input, name_size)?;
    let file_name_bytes = decrypt_file_name(obfuscated_name)
        .map_err(|_| GrufError::parsing_error("Failed to decrypt GRF 1.x file name"))?;
    let relative_path = string_from_win_1252(file_name_bytes.as_slice())?;
    let (input, _null_chars) = take_bytes(input, 4)?;
    let (input, size_tot_enc) = le_u32(input)?;
    let (input, size_compressed_aligned_enc) = le_u32(input)?;
    let (input, size) = le_u32(input)?;
    let (input, entry_type) = le_u8(input)?;
    let (input, offset) = le_u32(input)?;
    let size_compressed = (size_tot_enc - size - 0x02CB) as usize;
    Ok((
        input,
        GrfFileEntry {
            size_compressed,
            size_compressed_aligned: (size_compressed_aligned_enc - 0x92CB) as usize,
            size: size as usize,
            entry_type,
            offset: GRF_HEADER_SIZE as u64 + offset as u64,
            encryption: determine_file_encryption_101(&relative_path, size_compressed),
            relative_path,
        },
    ))
}

// Parses a file table entry for GRF 2.0
fn parse_grf_file_entry_200(input: &[u8]) -> Result<(&[u8], GrfFileEntry)> {
    let name_end = input
        .iter()
        .position(|&ch| ch == 0)
        .ok_or_else(|| GrufError::parsing_error("Unterminated GRF 2.0 file name"))?;
    let (input, name_bytes) = take_bytes(input, name_end)?;
    let relative_path = string_from_win_1252(name_bytes)?;
    let (input, _null_terminator) = take_bytes(input, 1)?;
    let (input, size_compressed) = le_u32(input)?;
    let (input, size_compressed_aligned) = le_u32(input)?;
    let (input, size) = le_u32(input)?;
    let (input, entry_type) = le_u8(input)?;
    let (input, offset) = le_u32(input)?;
    Ok((
        input,
        GrfFileEntry {
            relative_path,
            size_compressed: size_compressed as usize,
            size_compressed_aligned: size_compressed_aligned as usize,
            size: size as usize,
            entry_type,
            offset: GRF_HEADER_SIZE as u64 + offset as u64,
            encryption: GrfFileEncryption::Unencrypted,
        },
    ))
}

/// Parses up to `max_entries` entries, requiring at least one to succeed.
/// Mirrors the previous nom `fold_many_m_n!(1, max_entries, ...)` behaviour:
/// parsing stops (successfully) at the first entry that fails to parse,
/// as long as at least one entry was already parsed.
fn parse_grf_file_entries<'a>(
    mut input: &'a [u8],
    max_entries: usize,
    parse_entry: fn(&[u8]) -> Result<(&[u8], GrfFileEntry)>,
) -> Result<(&'a [u8], HashMap<String, GrfFileEntry>)> {
    let mut entries = HashMap::new();
    let mut parsed_count = 0;
    while parsed_count < max_entries {
        match parse_entry(input) {
            Ok((rest, item)) => {
                input = rest;
                parsed_count += 1;
                entries.insert(item.relative_path.clone(), item);
            }
            Err(e) => {
                if parsed_count == 0 {
                    return Err(e);
                }
                break;
            }
        }
    }
    if entries.is_empty() {
        return Err(GrufError::parsing_error("No GRF file entries parsed"));
    }
    Ok((input, entries))
}

fn parse_grf_file_entries_101(
    input: &[u8],
    files_count: usize,
) -> Result<(&[u8], HashMap<String, GrfFileEntry>)> {
    parse_grf_file_entries(
        input,
        files_count.saturating_sub(1),
        parse_grf_file_entry_101,
    )
}

fn parse_grf_file_entries_200(
    input: &[u8],
    files_count: usize,
) -> Result<(&[u8], HashMap<String, GrfFileEntry>)> {
    parse_grf_file_entries(input, files_count, parse_grf_file_entry_200)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_literal::hex;
    use std::path::PathBuf;
    use twox_hash::XxHash64;

    #[test]
    fn test_open_grf_container() {
        let grf_dir_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/tests/grf");
        let expected_content: HashMap<&str, (usize, u64)> = [
            (
                "data\\06guild_r.gat",
                (800014, u64::from_be_bytes(hex!("b740a01075ce37f2"))),
            ),
            (
                "data\\06guild_r.gnd",
                (454622, u64::from_be_bytes(hex!("213f0c61fff67856"))),
            ),
            (
                "data\\06guild_r.rsw",
                (69798, u64::from_be_bytes(hex!("519d99273b1b4d38"))),
            ),
            (
                "data\\sprite\\\u{B8}\u{F3}\u{BD}\u{BA}\u{C5}\u{CD}\\high_orc.act",
                (491076, u64::from_be_bytes(hex!("5f26d5f20679a2af"))),
            ),
            (
                "data\\sprite\\\u{B8}\u{F3}\u{BD}\u{BA}\u{C5}\u{CD}\\high_orc.spr",
                (250592, u64::from_be_bytes(hex!("b8356a4d4517df6e"))),
            ),
            (
                "data\\texture\\chdesk-side1.bmp",
                (33844, u64::from_be_bytes(hex!("b4bc113b3ca8a655"))),
            ),
            (
                "data\\texture\\chdesk-side2.bmp",
                (33844, u64::from_be_bytes(hex!("c81a827857725179"))),
            ),
            (
                "data\\texture\\chdesk-side3.bmp",
                (17460, u64::from_be_bytes(hex!("2c796a702a93682f"))),
            ),
        ]
        .iter()
        .cloned()
        .collect();
        let check_small_grf_entries = |grf: &mut GrfArchive| {
            let file_entries: Vec<GrfFileEntry> = grf.get_entries().cloned().collect();
            for file_entry in file_entries {
                let file_path: &str = &file_entry.relative_path[..];
                assert!(expected_content.contains_key(file_path));
                let (expected_size, expected_hash) = expected_content[file_path];
                assert_eq!(file_entry.size, expected_size);
                // Size check
                let file_content = grf.read_file_content(file_path).unwrap();
                assert_eq!(file_content.len(), expected_size);
                // Hash check
                let mut hasher = XxHash64::default();
                hasher.write(file_content.as_slice());
                assert_eq!(hasher.finish(), expected_hash);
            }
        };
        {
            let grf_path = grf_dir_path.join("200-empty.grf");
            let grf = GrfArchive::open(&grf_path).unwrap();
            assert_eq!(grf.file_count(), 0);
            assert_eq!(grf.version_major(), 2);
            assert_eq!(grf.version_minor(), 0);
        }

        {
            let grf_path = grf_dir_path.join("200-small.grf");
            let mut grf = GrfArchive::open(&grf_path).unwrap();
            assert_eq!(grf.file_count(), 8);
            assert_eq!(grf.version_major(), 2);
            assert_eq!(grf.version_minor(), 0);
            check_small_grf_entries(&mut grf);
        }

        {
            let grf_path = grf_dir_path.join("103-empty.grf");
            let grf = GrfArchive::open(&grf_path).unwrap();
            assert_eq!(grf.file_count(), 0);
            assert_eq!(grf.version_major(), 1);
            assert_eq!(grf.version_minor(), 3);
        }

        {
            let grf_path = grf_dir_path.join("103-small.grf");
            let mut grf = GrfArchive::open(&grf_path).unwrap();
            assert_eq!(grf.file_count(), 8);
            assert_eq!(grf.version_major(), 1);
            assert_eq!(grf.version_minor(), 3);
            check_small_grf_entries(&mut grf);
        }

        {
            let grf_path = grf_dir_path.join("102-empty.grf");
            let grf = GrfArchive::open(&grf_path).unwrap();
            assert_eq!(grf.file_count(), 0);
            assert_eq!(grf.version_major(), 1);
            assert_eq!(grf.version_minor(), 2);
        }

        {
            let grf_path = grf_dir_path.join("102-small.grf");
            let mut grf = GrfArchive::open(&grf_path).unwrap();
            assert_eq!(grf.file_count(), 8);
            assert_eq!(grf.version_major(), 1);
            assert_eq!(grf.version_minor(), 2);
            check_small_grf_entries(&mut grf);
        }
    }

    #[test]
    fn test_digit_count() {
        assert_eq!(1, digit_count(0));
        assert_eq!(1, digit_count(8));
        assert_eq!(2, digit_count(13));
        assert_eq!(2, digit_count(99));
        assert_eq!(3, digit_count(100));
        assert_eq!(8, digit_count(87654321));
    }
}
