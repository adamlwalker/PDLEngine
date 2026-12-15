//! FG-03 language detection and a bounded PJL preamble.

use crate::error::{unsupported, usage, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    PostScript,
    Eps,
    Pdf,
    Png,
    Jpeg,
    Tiff,
    Pcl5,
    PclXl,
    Xps,
    Text,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Language::PostScript => "postscript",
            Language::Eps => "eps",
            Language::Pdf => "pdf",
            Language::Png => "png",
            Language::Jpeg => "jpeg",
            Language::Tiff => "tiff",
            Language::Pcl5 => "pcl5",
            Language::PclXl => "pclxl",
            Language::Xps => "xps",
            Language::Text => "text",
        }
    }
}

pub fn parse_language(name: &str) -> Result<Language> {
    match name {
        "postscript" | "ps" => Ok(Language::PostScript),
        "eps" => Ok(Language::Eps),
        "pdf" => Ok(Language::Pdf),
        "png" => Ok(Language::Png),
        "jpeg" | "jpg" => Ok(Language::Jpeg),
        "tiff" | "tif" => Ok(Language::Tiff),
        "pcl5" | "pcl" => Ok(Language::Pcl5),
        "pclxl" => Ok(Language::PclXl),
        "xps" => Ok(Language::Xps),
        "text" => Ok(Language::Text),
        "auto" => Err(usage("E-language", "auto is not a forced language")),
        other => Err(usage("E-language", format!("unknown language `{other}`"))),
    }
}

/// Examine at most the first 8192 bytes. A forced language is not second-guessed.
pub fn detect(bytes: &[u8], forced: Option<Language>, text_input: bool) -> Result<Language> {
    if let Some(lang) = forced {
        return Ok(lang);
    }
    if bytes.is_empty() {
        return Err(unsupported("E-detect-empty", "input is empty"));
    }
    let window = &bytes[..bytes.len().min(8192)];
    if find_sub(window, b"\x1b%-12345X").is_some() {
        if let Some(lang) = pjl_language(window) {
            return Ok(lang);
        }
    }
    let head = &bytes[..bytes.len().min(1024)];
    if find_sub(head, b"%PDF-").is_some() {
        return Ok(Language::Pdf);
    }
    if bytes.starts_with(b"PK\x03\x04") {
        return Ok(Language::Xps);
    }
    if looks_like_postscript(bytes) {
        return Ok(if is_eps(bytes) {
            Language::Eps
        } else {
            Language::PostScript
        });
    }
    if bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return Ok(Language::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok(Language::Jpeg);
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Ok(Language::Tiff);
    }
    if find_sub(head, b") HP-PCL XL").is_some() {
        return Ok(Language::PclXl);
    }
    if pcl_escape(head) {
        return Ok(Language::Pcl5);
    }
    if text_input && looks_like_text(bytes) {
        return Ok(Language::Text);
    }
    Err(unsupported(
        "E-detect-unknown",
        "no page description or text encoding was recognized",
    ))
}

pub fn pjl_split(bytes: &[u8]) -> Option<(Language, usize)> {
    let uel = b"\x1b%-12345X";
    let start = find_sub(bytes, uel)?;
    let after = start + uel.len();
    let preamble = &bytes[after..bytes.len().min(after + 8192)];
    let lang = pjl_language(preamble)?;
    let enter = find_sub(preamble, b"ENTER LANGUAGE").unwrap_or(0);
    let nl = preamble[enter..]
        .iter()
        .position(|b| *b == b'\n')
        .map(|p| enter + p + 1)
        .unwrap_or(preamble.len());
    Some((lang, after + nl))
}

fn pjl_language(bytes: &[u8]) -> Option<Language> {
    let upper = String::from_utf8_lossy(bytes).to_ascii_uppercase();
    let line = upper.lines().find(|line| line.contains("ENTER LANGUAGE"))?;
    let value = line.split('=').nth(1)?.trim();
    if value.contains("POSTSCRIPT") {
        Some(Language::PostScript)
    } else if value.contains("PDF") {
        Some(Language::Pdf)
    } else if value.contains("PCLXL") {
        Some(Language::PclXl)
    } else if value.contains("PCL") {
        Some(Language::Pcl5)
    } else {
        None
    }
}

fn looks_like_postscript(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    if head.starts_with(b"%!PS") || head.starts_with(b"%!") {
        return true;
    }
    // A short binary introduction used by some drivers, then %!.
    let scan = &head[..head.len().min(128)];
    find_sub(scan, b"%!PS").is_some() || find_sub(scan, b"%!").is_some()
}

pub fn is_eps(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    for line in text.lines() {
        if line.starts_with('%') {
            if line.contains("EPSF") {
                return true;
            }
        } else if !line.is_empty() {
            break;
        }
    }
    false
}

/// Header bounding box, if the comment is in the header and is not `(atend)`.
pub fn eps_bounding_box(bytes: &[u8]) -> Result<Option<(f64, f64, f64, f64)>> {
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]);
    for line in text.lines() {
        if !line.starts_with('%') && !line.is_empty() {
            break;
        }
        let Some(rest) = line
            .strip_prefix("%%HiResBoundingBox:")
            .or_else(|| line.strip_prefix("%%BoundingBox:"))
        else {
            continue;
        };
        let rest = rest.trim();
        if rest.eq_ignore_ascii_case("(atend)") {
            return Ok(None);
        }
        let nums: Vec<f64> = rest
            .split_whitespace()
            .filter_map(|p| p.parse().ok())
            .collect();
        if nums.len() == 4 {
            return Ok(Some((nums[0], nums[1], nums[2], nums[3])));
        }
    }
    Ok(None)
}

fn pcl_escape(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == 0x1b {
            let next = bytes[i + 1];
            if next == b'E' || next == b'%' || next == b'&' || next == b'*' || next == b'(' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn looks_like_text(bytes: &[u8]) -> bool {
    if std::str::from_utf8(bytes).is_ok() {
        return true;
    }
    let odd = bytes.iter().filter(|b| *b < &9 || (*b > &13 && *b < &32)).count();
    odd * 20 < bytes.len()
}

fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_detection() {
        crate::covers!("FG03-REQ-001", "FG03-REQ-002", "FG03-REQ-006", "FG05-REQ-001");
    }

    #[test]
    fn signatures_follow_the_order() {
        assert_eq!(detect(b"%PDF-1.7\n", None, true).unwrap(), Language::Pdf);
        assert_eq!(detect(b"%!PS-Adobe-3.0\n", None, true).unwrap(), Language::PostScript);
        assert_eq!(
            detect(b"%!PS-Adobe-3.0 EPSF-3.0\n", None, true).unwrap(),
            Language::Eps
        );
        let mut pdf = vec![0u8; 500];
        pdf.extend(b"%PDF-1.4\n");
        assert_eq!(detect(&pdf, None, true).unwrap(), Language::Pdf);
        let png = [137, 80, 78, 71, 13, 10, 26, 10];
        assert_eq!(detect(&png, None, true).unwrap(), Language::Png);
        assert_eq!(detect(b"hello\n", None, true).unwrap(), Language::Text);
        assert_eq!(
            detect(b"\x1b%-12345X@PJL ENTER LANGUAGE = PCL\n\x1bE", None, true).unwrap(),
            Language::Pcl5
        );
        // A PostScript header wins over a later PCL escape.
        assert_eq!(
            detect(b"%!PS-Adobe-3.0\n(\x1bE) print\n", None, true).unwrap(),
            Language::PostScript
        );
        let err = detect(b"%PDF-1.4", Some(Language::PostScript), true).unwrap();
        assert_eq!(err, Language::PostScript);
    }
}
