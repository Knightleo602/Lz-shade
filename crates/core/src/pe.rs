//! Just enough PE reading to pull strings out of a DLL's version resource.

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
mod tests {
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
}
