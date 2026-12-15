//! FG-18 media, page selection, and placement.

use crate::error::{language, limit, usage, Result};
use crate::limits::page_edge_points;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

pub fn paper_size(name: &str) -> Result<Size> {
    let (width, height) = match name {
        "letter" => (612.0, 792.0),
        "legal" => (612.0, 1008.0),
        "tabloid" => (792.0, 1224.0),
        "ledger" => (1224.0, 792.0),
        "a3" => (841.89, 1190.55),
        "a4" => (595.28, 841.89),
        "a5" => (419.53, 595.28),
        "b5" => (498.90, 708.66),
        "executive" => (522.0, 756.0),
        _ => {
            return Err(usage(
                "E-paper-unknown",
                format!("unknown paper `{name}`"),
            ))
        }
    };
    Ok(Size { width, height })
}

/// Regions that do not use metric paper. Anything else with a region is metric.
/// A locale with no region, including `C` and `POSIX`, stays on letter so a
/// test that does not set a locale does not change page size.
pub fn locale_is_metric(tag: &str) -> bool {
    let tag = tag.split(['.', '@']).next().unwrap_or(tag);
    if tag.is_empty() || tag == "C" || tag == "POSIX" {
        return false;
    }
    let mut parts = tag.split(['_', '-']);
    let _lang = parts.next();
    let Some(region) = parts.next() else {
        return false;
    };
    !matches!(region, "US" | "LR" | "MM")
}

pub fn default_paper_name(metric: bool) -> &'static str {
    if metric { "a4" } else { "letter" }
}

/// Half away from zero. A 72-point edge at 72 dpi is 72 pixels.
pub fn points_to_pixels(points: f64, dpi: f64) -> Result<u32> {
    if !points.is_finite() || !dpi.is_finite() || dpi <= 0.0 || points <= 0.0 {
        return Err(usage("E-media-size", "page size and resolution must be positive"));
    }
    if points > page_edge_points() + 1e-6 {
        return Err(limit(
            "E-page-edge",
            format!("page edge {points} points exceeds {} inches", crate::limits::MAX_PAGE_EDGE_INCHES),
        ));
    }
    let px = ((points / 72.0) * dpi).round();
    if px < 1.0 {
        return Ok(1);
    }
    if px > u32::MAX as f64 {
        return Err(limit("E-page-edge", "pixel dimension overflow"));
    }
    Ok(px as u32)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub scale: f64,
    pub tx: f64,
    pub ty: f64,
}

/// Uniform scale that fits `content` inside `media`. Scale stays at 1 when the
/// page already fits and `upscale` is false.
pub fn fit_page(content: Size, media: Size, upscale: bool) -> Fit {
    let sx = media.width / content.width;
    let sy = media.height / content.height;
    let mut scale = sx.min(sy);
    if !scale.is_finite() || scale <= 0.0 {
        scale = 1.0;
    }
    if !upscale && scale > 1.0 {
        scale = 1.0;
    }
    let tx = (media.width - content.width * scale) / 2.0;
    let ty = (media.height - content.height * scale) / 2.0;
    Fit { scale, tx, ty }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    One(u32),
    Range { start: u32, end: u32 },
    Even,
    Odd,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageList {
    items: Vec<Item>,
}

impl PageList {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.is_empty() || text == "all" {
            return Ok(Self {
                items: vec![Item::All],
            });
        }
        let mut items = Vec::new();
        for part in text.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(usage("E-page-list", "empty page-list item"));
            }
            if part == "even" {
                items.push(Item::Even);
            } else if part == "odd" {
                items.push(Item::Odd);
            } else if let Some((a, b)) = part.split_once('-') {
                let start = parse_page(a)?;
                let end = parse_page(b)?;
                items.push(Item::Range { start, end });
            } else {
                items.push(Item::One(parse_page(part)?));
            }
        }
        Ok(Self { items })
    }

    pub fn is_all(&self) -> bool {
        matches!(self.items.as_slice(), [Item::All])
    }

    /// Ordered selection for a random-access document of `count` pages.
    /// Repeats and descending ranges are kept.
    pub fn random_access(&self, count: u32) -> Result<Vec<u32>> {
        let mut out = Vec::new();
        for item in &self.items {
            match *item {
                Item::All => {
                    for n in 1..=count {
                        out.push(n);
                    }
                }
                Item::One(n) => {
                    if n >= 1 && n <= count {
                        out.push(n);
                    }
                }
                Item::Range { start, end } => {
                    if start <= end {
                        for n in start..=end {
                            if n >= 1 && n <= count {
                                out.push(n);
                            }
                        }
                    } else {
                        for n in (end..=start).rev() {
                            if n >= 1 && n <= count {
                                out.push(n);
                            }
                        }
                    }
                }
                Item::Even => {
                    for n in 1..=count {
                        if n % 2 == 0 {
                            out.push(n);
                        }
                    }
                }
                Item::Odd => {
                    for n in 1..=count {
                        if n % 2 == 1 {
                            out.push(n);
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Streaming languages emit in generation order and cannot revisit a page.
    pub fn validate_streaming(&self) -> Result<()> {
        let mut last: Option<u32> = None;
        let mut saw_open = false;
        for item in &self.items {
            match *item {
                Item::All => {
                    if last.is_some() || saw_open {
                        return Err(usage(
                            "E-page-list",
                            "streaming page-list cannot repeat or go backwards",
                        ));
                    }
                    saw_open = true;
                }
                Item::Even | Item::Odd => {
                    if saw_open {
                        return Err(usage(
                            "E-page-list",
                            "streaming page-list cannot repeat or go backwards",
                        ));
                    }
                    // `even` alone is a forward filter. After an explicit page it
                    // would restart at 2, which is a descent or a repeat.
                    if last.is_some() {
                        return Err(usage(
                            "E-page-list",
                            "streaming page-list cannot repeat or go backwards",
                        ));
                    }
                    saw_open = true;
                }
                Item::One(n) => {
                    if saw_open || last.is_some_and(|p| n <= p) {
                        return Err(usage(
                            "E-page-list",
                            "streaming page-list cannot repeat or go backwards",
                        ));
                    }
                    last = Some(n);
                }
                Item::Range { start, end } => {
                    if end < start {
                        return Err(usage(
                            "E-page-list",
                            "streaming page-list cannot repeat or go backwards",
                        ));
                    }
                    if saw_open || last.is_some_and(|p| start <= p) {
                        return Err(usage(
                            "E-page-list",
                            "streaming page-list cannot repeat or go backwards",
                        ));
                    }
                    last = Some(end);
                }
            }
        }
        Ok(())
    }

    pub fn selects_streaming(&self, page: u32) -> bool {
        if self.is_all() {
            return true;
        }
        self.items.iter().any(|item| match *item {
            Item::All => true,
            Item::One(n) => n == page,
            Item::Range { start, end } => page >= start && page <= end,
            Item::Even => page % 2 == 0,
            Item::Odd => page % 2 == 1,
        })
    }
}

fn parse_page(text: &str) -> Result<u32> {
    let text = text.trim();
    let n: u32 = text
        .parse()
        .map_err(|_| usage("E-page-list", format!("bad page `{text}`")))?;
    if n == 0 {
        return Err(usage("E-page-list", "page numbers are 1-based"));
    }
    Ok(n)
}

/// Orientation swaps media width and height before placement when landscape.
pub fn orient(size: Size, orientation: &str) -> Result<Size> {
    match orientation {
        "portrait" | "as-document" => Ok(size),
        "landscape" => Ok(Size {
            width: size.height,
            height: size.width,
        }),
        _ => Err(usage(
            "E-orientation",
            format!("unknown orientation `{orientation}`"),
        )),
    }
}

pub fn check_n_up(n: i64) -> Result<u32> {
    match n {
        1 | 2 | 4 | 6 | 8 | 9 => Ok(n as u32),
        _ => Err(language(
            "E-n-up",
            "n-up must be 1, 2, 4, 6, 8, or 9",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_geometry() {
        crate::covers!(
            "FG18-REQ-001",
            "FG18-REQ-002",
            "FG18-REQ-004",
            "FG18-REQ-006",
            "FG18-REQ-007",
            "FG18-REQ-010",
            "FG18-REQ-011",
            "FG15-REQ-011",
            "SHR-001"
        );
    }

    #[test]
    fn paper_table_and_locale() {
        assert_eq!(paper_size("letter").unwrap().width, 612.0);
        assert_eq!(paper_size("a4").unwrap().height, 841.89);
        assert!(paper_size("quarto").is_err());
        assert!(!locale_is_metric("C"));
        assert!(!locale_is_metric("en_US.UTF-8"));
        assert!(locale_is_metric("fr_FR.UTF-8"));
        assert!(locale_is_metric("en_GB"));
        assert_eq!(default_paper_name(false), "letter");
        assert_eq!(default_paper_name(true), "a4");
    }

    #[test]
    fn pixel_rounding_is_half_away_from_zero() {
        assert_eq!(points_to_pixels(72.0, 72.0).unwrap(), 72);
        assert_eq!(points_to_pixels(72.0, 300.0).unwrap(), 300);
        assert!(points_to_pixels(200.0 * 72.0 + 10.0, 72.0).is_err());
    }

    #[test]
    fn fit_does_not_upscale_by_default() {
        let fit = fit_page(
            Size { width: 100.0, height: 50.0 },
            Size { width: 200.0, height: 200.0 },
            false,
        );
        assert_eq!(fit.scale, 1.0);
        assert!((fit.tx - 50.0).abs() < 1e-9);
        let fit = fit_page(
            Size { width: 100.0, height: 50.0 },
            Size { width: 200.0, height: 200.0 },
            true,
        );
        assert!((fit.scale - 2.0).abs() < 1e-9);
    }

    #[test]
    fn page_list_orders_and_streaming() {
        let list = PageList::parse("1,3-5,8,even").unwrap();
        assert_eq!(
            list.random_access(8).unwrap(),
            vec![1, 3, 4, 5, 8, 2, 4, 6, 8]
        );
        let even = PageList::parse("even").unwrap();
        assert_eq!(even.random_access(4).unwrap(), vec![2, 4]);
        assert!(even.validate_streaming().is_ok());
        assert!(even.selects_streaming(2));
        assert!(!even.selects_streaming(3));
        let desc = PageList::parse("5-3").unwrap();
        assert_eq!(desc.random_access(5).unwrap(), vec![5, 4, 3]);
        assert!(desc.validate_streaming().is_err());
        assert!(PageList::parse("3,1").unwrap().validate_streaming().is_err());
        assert!(PageList::parse("1,3-5").unwrap().validate_streaming().is_ok());
    }

    #[test]
    fn landscape_swaps_axes() {
        let s = orient(paper_size("letter").unwrap(), "landscape").unwrap();
        assert_eq!(s.width, 792.0);
        assert_eq!(s.height, 612.0);
    }
}
