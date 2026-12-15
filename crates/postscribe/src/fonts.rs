//! The standard 14 font names and their widths.
//!
//! The widths are the PDF standard widths, in thousandths of an em.
//! The outlines are Postscribe's own Latin face. They are not Adobe's drawings.

/// A name from the standard set, or `postscribe-mono` when the name is unknown.
pub fn canonical(name: &str) -> &'static str {
    match name.trim_start_matches('/') {
        "Helvetica" | "Helvetica-Bold" | "Helvetica-Oblique" | "Helvetica-BoldOblique"
        | "postscribe-sans" => "Helvetica",
        "Times-Roman" | "Times-Bold" | "Times-Italic" | "Times-BoldItalic" | "Times"
        | "postscribe-serif" => "Times-Roman",
        "Courier" | "Courier-Bold" | "Courier-Oblique" | "Courier-BoldOblique"
        | "postscribe-mono" => "Courier",
        "Symbol" => "Symbol",
        "ZapfDingbats" => "ZapfDingbats",
        _ => "postscribe-mono",
    }
}

/// True when `name` is one of the standard 14 or a Postscribe face name.
pub fn is_known(name: &str) -> bool {
    !matches!(canonical(name), "postscribe-mono") || name.trim_start_matches('/') == "postscribe-mono"
}

/// Advance in ems. Courier is 0.6 for every character.
pub fn advance_em(name: &str, ch: char) -> f64 {
    width_units(name, ch) as f64 / 1000.0
}

fn width_units(name: &str, ch: char) -> u16 {
    let code = ch as u32;
    if !(32..127).contains(&code) {
        return match canonical(name) {
            "Helvetica" => 556,
            "Times-Roman" => 444,
            "Symbol" | "ZapfDingbats" => 500,
            _ => 600,
        };
    }
    let index = (code - 32) as usize;
    match canonical(name) {
        "Helvetica" => HELVETICA[index],
        "Times-Roman" => TIMES[index],
        "Symbol" | "ZapfDingbats" => 500,
        _ => 600,
    }
}

// Helvetica widths for U+0020 through U+007E.
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 556, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

// Times-Roman widths for U+0020 through U+007E.
const TIMES: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278, 500, 500, 500,
    500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444, 921, 722, 667, 667, 722, 611,
    556, 722, 722, 333, 389, 722, 611, 889, 722, 722, 556, 722, 667, 556, 611, 722, 722, 944, 722,
    722, 611, 333, 278, 333, 469, 500, 333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500,
    278, 778, 500, 500, 500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_faces_have_distinct_widths() {
        assert!((advance_em("Courier", 'W') - 0.6).abs() < 1e-9);
        assert!((advance_em("Helvetica", 'i') - 0.222).abs() < 1e-9);
        assert!(advance_em("Helvetica", 'W') > advance_em("Helvetica", 'i'));
        assert!((advance_em("Times-Roman", ' ') - 0.25).abs() < 1e-9);
        assert_eq!(canonical("Helvetica-Bold"), "Helvetica");
        assert!(!is_known("F1"));
        assert!(is_known("Symbol"));
    }
}
