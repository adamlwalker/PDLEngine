//! SHR-007 output name templates.

use crate::error::{usage, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedName {
    pub stdout: bool,
    pub path: String,
}

/// Expand `{page}`, `{page:03}`, `{source}`, and doubled braces.
/// A template of `-` is standard output. A name that begins with `%` is literal.
pub fn expand(template: &str, page: u32, source: Option<u32>) -> Result<ExpandedName> {
    if template == "-" {
        return Ok(ExpandedName {
            stdout: true,
            path: "-".into(),
        });
    }
    if let Some(rest) = template.strip_prefix('%') {
        return Ok(ExpandedName {
            stdout: false,
            path: rest.to_string(),
        });
    }
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            if chars.peek() == Some(&'{') {
                chars.next();
                out.push('{');
                continue;
            }
            let mut body = String::new();
            let mut closed = false;
            for c in chars.by_ref() {
                if c == '}' {
                    closed = true;
                    break;
                }
                body.push(c);
            }
            if !closed {
                return Err(usage("E-output-name", "unclosed '{' in output template"));
            }
            out.push_str(&field(&body, page, source)?);
        } else if c == '}' {
            if chars.peek() == Some(&'}') {
                chars.next();
                out.push('}');
            } else {
                return Err(usage("E-output-name", "unmatched '}' in output template"));
            }
        } else {
            out.push(c);
        }
    }
    Ok(ExpandedName {
        stdout: false,
        path: out,
    })
}

fn field(body: &str, page: u32, source: Option<u32>) -> Result<String> {
    if body == "page" {
        return Ok(page.to_string());
    }
    if let Some(width) = body.strip_prefix("page:") {
        let width: usize = width
            .parse()
            .map_err(|_| usage("E-output-name", "page width must be an integer"))?;
        return Ok(format!("{page:0width$}"));
    }
    if body == "source" {
        let n = source.ok_or_else(|| usage("E-output-name", "`{source}` is unknown for this page"))?;
        return Ok(n.to_string());
    }
    Err(usage(
        "E-output-name",
        format!("unknown template field `{{{body}}}`"),
    ))
}

pub fn has_page_field(template: &str) -> bool {
    if template.starts_with('%') || template == "-" {
        return true;
    }
    template.contains("{page}") || template.contains("{page:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_output_names() {
        crate::covers!("SHR-007", "FG18-REQ-011");
    }

    #[test]
    fn page_and_source_and_padding() {
        let n = expand("out-{page:03}-s{source}.png", 1, Some(2)).unwrap();
        assert_eq!(n.path, "out-001-s2.png");
        let n = expand("p{page}.png", 2, Some(4)).unwrap();
        assert_eq!(n.path, "p2.png");
        let n = expand("{{page}}", 3, Some(3)).unwrap();
        assert_eq!(n.path, "{page}");
        assert!(expand("-", 1, None).unwrap().stdout);
        assert_eq!(expand("%weird{page}.png", 9, None).unwrap().path, "weird{page}.png");
    }
}
