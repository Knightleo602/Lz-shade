//! Small edits to ReShade's ini files that leave everything else untouched.

/// Returns the value of `key` in `[section]`. Names match case-insensitively.
pub fn get<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut in_section = false;
    for line in text.lines() {
        if let Some(name) = section_name(line) {
            in_section = name.eq_ignore_ascii_case(section);
        } else if in_section
            && let Some((k, v)) = key_value(line)
            && k.eq_ignore_ascii_case(key)
        {
            return Some(v);
        }
    }
    None
}

/// Returns `text` with `key` in `[section]` set to `value`, or removed when
/// `value` is `None`. Line order, comments and line endings are kept.
pub fn set(text: &str, section: &str, key: &str, value: Option<&str>) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = Vec::new();
    let mut in_section = false;
    let mut found_section = false;
    let mut handled = false;
    // Where to add the key if the section doesn't have it: after the
    // section's last non-blank line.
    let mut insert_at = None;

    for line in text.lines() {
        if let Some(name) = section_name(line) {
            in_section = !handled && name.eq_ignore_ascii_case(section);
            if in_section {
                found_section = true;
                insert_at = Some(lines.len() + 1);
            }
            lines.push(line.to_owned());
            continue;
        }
        if in_section && !handled {
            if key_value(line).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key)) {
                if let Some(value) = value {
                    lines.push(format!("{key}={value}"));
                }
                handled = true;
                continue;
            }
            if !line.trim().is_empty() {
                insert_at = Some(lines.len() + 1);
            }
        }
        lines.push(line.to_owned());
    }

    if let (false, Some(value)) = (handled, value) {
        let entry = format!("{key}={value}");
        match (found_section, insert_at) {
            (true, Some(at)) => lines.insert(at, entry),
            _ => {
                if lines.last().is_some_and(|last| !last.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push(format!("[{section}]"));
                lines.push(entry);
            }
        }
    }

    let mut out = lines.join(newline);
    if text.ends_with('\n') || text.is_empty() {
        out.push_str(newline);
    }
    out
}

fn section_name(line: &str) -> Option<&str> {
    line.trim_start_matches('\u{feff}')
        .trim()
        .strip_prefix('[')?
        .strip_suffix(']')
}

fn key_value(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with([';', '#']) {
        return None;
    }
    let (key, value) = trimmed.split_once('=')?;
    Some((key.trim(), value.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "[GENERAL]\nEffectSearchPaths=.\\reshade-shaders\\Shaders\\**\nIntermediateCachePath=C:\\Users\\someone\\Temp\\ReShade\n\n[INPUT]\nKeyOverlay=113,0,1,0\n";

    #[test]
    fn gets_values() {
        assert_eq!(get(SAMPLE, "input", "keyoverlay"), Some("113,0,1,0"));
        assert_eq!(get(SAMPLE, "GENERAL", "Missing"), None);
    }

    #[test]
    fn removes_key() {
        let out = set(SAMPLE, "GENERAL", "IntermediateCachePath", None);
        assert_eq!(
            out,
            "[GENERAL]\nEffectSearchPaths=.\\reshade-shaders\\Shaders\\**\n\n[INPUT]\nKeyOverlay=113,0,1,0\n"
        );
    }

    #[test]
    fn replaces_key() {
        let out = set(SAMPLE, "INPUT", "KeyOverlay", Some("36,0,0,0"));
        assert_eq!(get(&out, "INPUT", "KeyOverlay"), Some("36,0,0,0"));
        assert_eq!(out.matches("KeyOverlay").count(), 1);
    }

    #[test]
    fn adds_key_at_end_of_existing_section() {
        let out = set(SAMPLE, "GENERAL", "NoDebugInfo", Some("1"));
        assert!(out.contains("ReShade\nNoDebugInfo=1\n\n[INPUT]"), "{out}");
    }

    #[test]
    fn adds_missing_section() {
        let out = set(SAMPLE, "SCREENSHOT", "SavePath", Some(".\\shots\\"));
        assert!(
            out.ends_with("KeyOverlay=113,0,1,0\n\n[SCREENSHOT]\nSavePath=.\\shots\\\n"),
            "{out}"
        );
    }

    #[test]
    fn keeps_crlf() {
        let crlf = SAMPLE.replace('\n', "\r\n");
        let out = set(&crlf, "GENERAL", "IntermediateCachePath", None);
        assert!(!out.contains("IntermediateCachePath"));
        assert!(out.ends_with("KeyOverlay=113,0,1,0\r\n"));
        assert!(!out.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn handles_utf8_bom() {
        let bom = format!("\u{feff}{SAMPLE}");
        assert_eq!(
            get(&bom, "GENERAL", "EffectSearchPaths"),
            Some(r".\reshade-shaders\Shaders\**")
        );
        let out = set(&bom, "GENERAL", "NoDebugInfo", Some("1"));
        assert_eq!(out.matches("[GENERAL]").count(), 1, "{out}");
        assert_eq!(get(&out, "GENERAL", "NoDebugInfo"), Some("1"));
    }
}
