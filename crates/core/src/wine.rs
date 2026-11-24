//! Telling Wine's own DLLs apart from real Windows ones.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DllKind {
    Missing,
    /// Wine's own implementation, which is what a fresh prefix has.
    WineBuiltin,
    /// A stub Wine writes so Windows programs see the file exists.
    WinePlaceholder,
    /// A real Windows DLL, such as Microsoft's d3dcompiler_47 or DXVK's dxgi.
    Native,
}

// winebuild stamps these right after the 64-byte DOS header.
const SIGNATURE_OFFSET: usize = 0x40;
const BUILTIN_SIGNATURE: &[u8] = b"Wine builtin DLL";
const PLACEHOLDER_SIGNATURE: &[u8] = b"Wine placeholder DLL";

pub fn dll_kind(path: &Path) -> io::Result<DllKind> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(DllKind::Missing),
        Err(err) => return Err(err),
    };
    let mut head = Vec::with_capacity(0x60);
    file.take(0x60).read_to_end(&mut head)?;
    Ok(classify(&head))
}

fn classify(head: &[u8]) -> DllKind {
    let signature = head.get(SIGNATURE_OFFSET..).unwrap_or_default();
    if signature.starts_with(BUILTIN_SIGNATURE) {
        DllKind::WineBuiltin
    } else if signature.starts_with(PLACEHOLDER_SIGNATURE) {
        DllKind::WinePlaceholder
    } else {
        DllKind::Native
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_with(signature: &[u8]) -> Vec<u8> {
        let mut head = b"MZ".to_vec();
        head.resize(SIGNATURE_OFFSET, 0);
        head.extend_from_slice(signature);
        head
    }

    #[test]
    fn recognizes_wine_dlls() {
        assert_eq!(
            classify(&header_with(BUILTIN_SIGNATURE)),
            DllKind::WineBuiltin
        );
        assert_eq!(
            classify(&header_with(PLACEHOLDER_SIGNATURE)),
            DllKind::WinePlaceholder
        );
    }

    #[test]
    fn anything_else_is_native() {
        assert_eq!(
            classify(&header_with(b"This program cannot be run in DOS mode.")),
            DllKind::Native
        );
        assert_eq!(classify(b"MZ"), DllKind::Native);
    }
}
