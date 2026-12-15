//! Requirement ids named by tests. The report is the list of `covers!` invocations.

use std::fs;
use std::path::Path;

pub fn covered_ids(root: &Path) -> Vec<String> {
    let mut ids = Vec::new();
    walk(root, &mut ids);
    ids.sort();
    ids.dedup();
    ids
}

fn walk(dir: &Path, ids: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name == "target" || name == "SRS" {
                continue;
            }
            walk(&path, ids);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            if let Ok(text) = fs::read_to_string(&path) {
                collect(&text, ids);
            }
        }
    }
}

fn collect(text: &str, ids: &mut Vec<String>) {
    let mut rest = text;
    while let Some(start) = rest.find("covers!(") {
        rest = &rest[start + "covers!(".len()..];
        let end = rest.find(");").unwrap_or(rest.len());
        let body = &rest[..end];
        for token in body.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
            if token.starts_with("FG") || token.starts_with("SHR") || token.starts_with("TST") {
                ids.push(token.to_string());
            }
        }
        rest = &rest[end..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_trace() {
        crate::covers!("TST-009");
    }

    #[test]
    fn named_requirements_are_well_formed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let ids = covered_ids(&root);
        assert!(ids.iter().any(|id| id == "FG01-REQ-001"));
        assert!(ids.iter().any(|id| id == "FG19-REQ-001"));
        assert!(ids.iter().any(|id| id == "SHR-004"));
        for id in &ids {
            assert!(
                id.starts_with("FG") || id.starts_with("SHR-") || id.starts_with("TST-"),
                "{id}"
            );
        }
    }
}
