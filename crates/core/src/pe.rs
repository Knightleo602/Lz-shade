//! Just enough PE reading to pull strings out of a DLL's version resource,
//! to see which DLLs an exe imports, and whether it's 32 or 64-bit.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Whether a Windows program is 32 or 64-bit. Game files write it as
/// `bits: 32` or `bits: 64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum Bitness {
    Bits32,
    Bits64,
}

impl Bitness {
    pub fn describe(self) -> &'static str {
        match self {
            Bitness::Bits32 => "32-bit",
            Bitness::Bits64 => "64-bit",
        }
    }
}

impl From<Bitness> for u32 {
    fn from(bits: Bitness) -> u32 {
        match bits {
            Bitness::Bits32 => 32,
            Bitness::Bits64 => 64,
        }
    }
}

impl TryFrom<u32> for Bitness {
    type Error = String;

    fn try_from(bits: u32) -> Result<Self, String> {
        match bits {
            32 => Ok(Bitness::Bits32),
            64 => Ok(Bitness::Bits64),
            _ => Err(format!("`bits` is 32 or 64, not {bits}")),
        }
    }
}

/// Whether the program at `path` is 32 or 64-bit, from its headers alone.
pub fn bitness(path: &Path) -> io::Result<Bitness> {
    Ok(read_headers(&mut File::open(path)?)?.bitness)
}

/// Whether the program in `bytes` is 32 or 64-bit, or `None` if it isn't one.
pub fn bitness_of(bytes: &[u8]) -> Option<Bitness> {
    read_headers(&mut io::Cursor::new(bytes))
        .ok()
        .map(|headers| headers.bitness)
}

/// The DLLs a PE file imports, delay-loaded ones included, in lower case.
///
/// Only the headers and the import tables are read, so this is quick even
/// for a game exe of a few hundred megabytes.
pub fn imports(path: &Path) -> io::Result<Vec<String>> {
    read_imports(&mut File::open(path)?)
}

/// The parts of a PE's headers the readers here use.
struct Headers {
    /// Where the `PE\0\0` signature is.
    pe: u64,
    section_count: usize,
    optional_size: usize,
    optional: Vec<u8>,
    bitness: Bitness,
}

fn read_headers<R: Read + Seek>(file: &mut R) -> io::Result<Headers> {
    let dos = read_at(file, 0, 64)?;
    if !dos.starts_with(b"MZ") {
        return Err(not_pe());
    }
    let pe = u64::from(le_u32(&dos, 0x3c)?);
    let head = read_at(file, pe, 24)?;
    if !head.starts_with(b"PE\0\0") {
        return Err(not_pe());
    }
    let section_count = usize::from(le_u16(&head, 6)?).min(96);
    let optional_size = usize::from(le_u16(&head, 20)?).min(4096);
    let optional = read_at(file, pe + 24, optional_size)?;
    // The optional header starts with its magic: PE32 for 32-bit programs,
    // PE32+ for 64-bit ones.
    let bitness = match le_u16(&optional, 0)? {
        0x10b => Bitness::Bits32,
        0x20b => Bitness::Bits64,
        _ => return Err(not_pe()),
    };
    Ok(Headers {
        pe,
        section_count,
        optional_size,
        optional,
        bitness,
    })
}

fn read_imports<R: Read + Seek>(file: &mut R) -> io::Result<Vec<String>> {
    let Headers {
        pe,
        section_count,
        optional_size,
        optional,
        bitness,
    } = read_headers(file)?;
    // Where the data directory count and the directories start: PE32+ has
    // wider fields before them.
    let (count_at, dirs_at) = match bitness {
        Bitness::Bits32 => (92, 96),
        Bitness::Bits64 => (108, 112),
    };
    let dir_count = le_u32(&optional, count_at)? as usize;
    let directory = |index: usize| -> io::Result<Option<(u32, u32)>> {
        if index >= dir_count {
            return Ok(None);
        }
        let at = dirs_at + index * 8;
        let (rva, size) = (le_u32(&optional, at)?, le_u32(&optional, at + 4)?);
        Ok((rva != 0 && size != 0).then_some((rva, size)))
    };

    let table = read_at(file, pe + 24 + optional_size as u64, section_count * 40)?;
    let sections: Vec<Section> = table
        .as_chunks::<40>()
        .0
        .iter()
        .map(|s| {
            Ok(Section {
                virtual_address: le_u32(s, 12)?,
                virtual_size: le_u32(s, 8)?.max(le_u32(s, 16)?),
                raw_offset: le_u32(s, 20)?,
            })
        })
        .collect::<io::Result<_>>()?;

    let mut names = Vec::new();
    // The import directory (1) has 20-byte entries with the name's address
    // at 12; the delay-load directory (13) has 32-byte entries with it at 4.
    for (index, entry_size, name_at) in [(1, 20, 12), (13, 32, 4)] {
        let Some((rva, size)) = directory(index)? else {
            continue;
        };
        let Some(offset) = file_offset(&sections, rva) else {
            continue;
        };
        let count = (size as usize / entry_size).min(1024);
        let entries = read_at(file, offset, count * entry_size)?;
        for entry in entries.chunks_exact(entry_size) {
            if entry.iter().all(|&b| b == 0) {
                break;
            }
            let Some(at) = file_offset(&sections, le_u32(entry, name_at)?) else {
                continue;
            };
            let name = read_c_string(file, at)?;
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    Ok(names)
}

struct Section {
    virtual_address: u32,
    virtual_size: u32,
    raw_offset: u32,
}

/// Where the data at a relative virtual address sits in the file.
fn file_offset(sections: &[Section], rva: u32) -> Option<u64> {
    sections.iter().find_map(|s| {
        let within = rva.checked_sub(s.virtual_address)?;
        (within < s.virtual_size).then(|| u64::from(s.raw_offset) + u64::from(within))
    })
}

fn read_at<R: Read + Seek>(file: &mut R, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// A DLL name, which is ASCII, up to its terminating zero.
fn read_c_string<R: Read + Seek>(file: &mut R, offset: u64) -> io::Result<String> {
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(256).read_to_end(&mut bytes)?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Ok(String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase())
}

fn le_u16(bytes: &[u8], at: usize) -> io::Result<u16> {
    let field = bytes.get(at..at + 2).ok_or_else(not_pe)?;
    Ok(u16::from_le_bytes([field[0], field[1]]))
}

fn le_u32(bytes: &[u8], at: usize) -> io::Result<u32> {
    let field = bytes.get(at..at + 4).ok_or_else(not_pe)?;
    Ok(u32::from_le_bytes([field[0], field[1], field[2], field[3]]))
}

fn not_pe() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "not a Windows program")
}

/// Returns the value stored under `key` (for example `"ProductName"`) in a
/// PE file's version resource.
///
/// This scans for the UTF-16 key instead of walking the resource tree, which
/// is enough for DLLs with a single version block, like ReShade's. It searches
/// from the end because the resource section is near the end of the file.
pub fn version_string(bytes: &[u8], key: &str) -> Option<String> {
    let needle = utf16z(key);
    let start = bytes
        .windows(needle.len())
        .rposition(|window| window == needle.as_slice())?
        + needle.len();

    let mut units = bytes[start..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .peekable();
    // The value starts on the next 32-bit boundary, so skip one padding unit.
    if units.peek() == Some(&0) {
        units.next();
    }
    let value: Vec<u16> = units.take_while(|&unit| unit != 0).take(256).collect();

    let value = String::from_utf16(&value).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// `s` as null-terminated little-endian UTF-16 bytes.
fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn reads_value_after_padding() {
        let mut bytes = vec![0xAA; 7];
        bytes.extend(utf16z("ProductVersion"));
        bytes.extend([0, 0]);
        bytes.extend(utf16z("6.7.3"));
        assert_eq!(
            version_string(&bytes, "ProductVersion").as_deref(),
            Some("6.7.3")
        );
    }

    #[test]
    fn reads_value_without_padding() {
        let mut bytes = utf16z("ProductName");
        bytes.extend(utf16z("ReShade"));
        assert_eq!(
            version_string(&bytes, "ProductName").as_deref(),
            Some("ReShade")
        );
    }

    #[test]
    fn missing_key_is_none() {
        assert_eq!(version_string(b"no version here", "ProductVersion"), None);
    }

    fn put(bytes: &mut Vec<u8>, at: usize, value: &[u8]) {
        if bytes.len() < at + value.len() {
            bytes.resize(at + value.len(), 0);
        }
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    /// A stand-in DLL of `bits` whose version resource says `product` and
    /// `version`, like a real ReShade (`"ReShade"`) or someone else's.
    pub(crate) fn fake_dll(product: &str, version: &str, bits: Bitness) -> Vec<u8> {
        let mut dll = fake_exe(bits, &["kernel32.dll"], &[]);
        for text in ["ProductName", product, "ProductVersion", version] {
            dll.extend(utf16z(text));
        }
        dll
    }

    /// A PE with one section, mapped at 0x1000 from file offset 0x400,
    /// importing `imported` and delay-loading `delayed`.
    pub(crate) fn fake_exe(bitness: Bitness, imported: &[&str], delayed: &[&str]) -> Vec<u8> {
        // The optional header's size, magic and where its data directories
        // start, for PE32 and PE32+.
        let (optional_size, magic, dirs_at) = match bitness {
            Bitness::Bits32 => (224, 0x10bu16, 96),
            Bitness::Bits64 => (240, 0x20bu16, 112),
        };
        let mut exe = Vec::new();
        put(&mut exe, 0, b"MZ");
        put(&mut exe, 0x3c, &0x80u32.to_le_bytes());
        put(&mut exe, 0x80, b"PE\0\0");
        put(&mut exe, 0x80 + 6, &1u16.to_le_bytes());
        put(&mut exe, 0x80 + 20, &(optional_size as u16).to_le_bytes());
        let optional = 0x80 + 24;
        put(&mut exe, optional, &magic.to_le_bytes());
        put(&mut exe, optional + dirs_at - 4, &16u32.to_le_bytes());
        let section = optional + optional_size;
        put(&mut exe, section + 8, &0x1000u32.to_le_bytes()); // virtual size
        put(&mut exe, section + 12, &0x1000u32.to_le_bytes()); // virtual address
        put(&mut exe, section + 16, &0x1000u32.to_le_bytes()); // raw size
        put(&mut exe, section + 20, &0x400u32.to_le_bytes()); // raw offset

        // Names from 0x1800, then the tables at 0x1000 (imports) and
        // 0x1400 (delay loads), each ending in an empty entry.
        let mut name_rva = 0x1800u32;
        for (dir, table, entry_size, name_at, names) in [
            (1, 0x1000u32, 20, 12, imported),
            (13, 0x1400u32, 32, 4, delayed),
        ] {
            let size = (names.len() as u32 + 1) * entry_size as u32;
            put(&mut exe, optional + dirs_at + dir * 8, &table.to_le_bytes());
            put(
                &mut exe,
                optional + dirs_at + dir * 8 + 4,
                &size.to_le_bytes(),
            );
            for (i, name) in names.iter().enumerate() {
                let entry = (table - 0x1000 + 0x400) as usize + i * entry_size;
                put(&mut exe, entry + name_at, &name_rva.to_le_bytes());
                put(
                    &mut exe,
                    (name_rva - 0x1000 + 0x400) as usize,
                    name.as_bytes(),
                );
                name_rva += name.len() as u32 + 1;
            }
        }
        put(&mut exe, 0x1400 + 1, &[0]);
        exe
    }

    #[test]
    fn lists_imports_and_delay_loads() {
        for bitness in [Bitness::Bits32, Bitness::Bits64] {
            let exe = fake_exe(
                bitness,
                &["KERNEL32.dll", "d3d11.dll", "DXGI.dll"],
                &["XInput1_4.dll"],
            );
            let names = read_imports(&mut io::Cursor::new(exe)).unwrap();
            assert_eq!(
                names,
                ["kernel32.dll", "d3d11.dll", "dxgi.dll", "xinput1_4.dll"],
                "{bitness:?}"
            );
        }
    }

    #[test]
    fn tells_32_and_64_bit_apart() {
        for bitness in [Bitness::Bits32, Bitness::Bits64] {
            let exe = fake_exe(bitness, &["d3d9.dll"], &[]);
            assert_eq!(bitness_of(&exe), Some(bitness));
        }
        assert_eq!(bitness_of(b"MZ not really"), None);
    }

    #[test]
    fn reads_bits_as_32_or_64() {
        assert_eq!(Bitness::try_from(32), Ok(Bitness::Bits32));
        assert_eq!(u32::from(Bitness::Bits64), 64);
        assert!(Bitness::try_from(16).unwrap_err().contains("32 or 64"));
    }

    #[test]
    fn refuses_what_isnt_pe() {
        assert!(read_imports(&mut io::Cursor::new(b"#!/bin/sh\n".to_vec())).is_err());
        assert!(read_imports(&mut io::Cursor::new(vec![0; 4096])).is_err());
        // A PE whose optional header is neither PE32 nor PE32+.
        let mut odd = fake_exe(Bitness::Bits64, &[], &[]);
        put(&mut odd, 0x80 + 24, &0x107u16.to_le_bytes());
        assert!(read_imports(&mut io::Cursor::new(odd)).is_err());
    }
}
