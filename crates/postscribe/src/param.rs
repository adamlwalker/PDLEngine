//! SHR-003 parameter store. Names are kebab-case. Unknown names are errors.

use std::collections::BTreeMap;

use crate::error::{usage, Result};
use crate::limits::{DEFAULT_MAX_MEMORY, DEFAULT_MAX_PAGES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Engine,
    Job,
    Sink,
    Document,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int,
    Real,
    Name,
    Str,
    Bytes,
    List,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<Value>),
}

impl Value {
    pub fn kind(&self) -> Kind {
        match self {
            Value::Bool(_) => Kind::Bool,
            Value::Int(_) => Kind::Int,
            Value::Real(_) => Kind::Real,
            Value::Name(_) => Kind::Name,
            Value::Str(_) => Kind::Str,
            Value::Bytes(_) => Kind::Bytes,
            Value::List(_) => Kind::List,
        }
    }

    pub fn as_bool(&self) -> Result<bool> {
        match self {
            Value::Bool(v) => Ok(*v),
            _ => Err(usage("E-param-type", "expected a bool")),
        }
    }

    pub fn as_int(&self) -> Result<i64> {
        match self {
            Value::Int(v) => Ok(*v),
            Value::Real(v) if v.fract() == 0.0 => Ok(*v as i64),
            _ => Err(usage("E-param-type", "expected an integer")),
        }
    }

    pub fn as_real(&self) -> Result<f64> {
        match self {
            Value::Real(v) => Ok(*v),
            Value::Int(v) => Ok(*v as f64),
            _ => Err(usage("E-param-type", "expected a real")),
        }
    }

    pub fn as_name(&self) -> Result<&str> {
        match self {
            Value::Name(v) | Value::Str(v) => Ok(v),
            _ => Err(usage("E-param-type", "expected a name")),
        }
    }

    pub fn as_bytes(&self) -> Result<&[u8]> {
        match self {
            Value::Bytes(v) => Ok(v),
            Value::Str(v) => Ok(v.as_bytes()),
            _ => Err(usage("E-param-type", "expected bytes")),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ParamDef {
    pub name: &'static str,
    pub kind: Kind,
    pub scope: Scope,
    pub group: &'static str,
    pub included: bool,
}

/// Definitions known to this build. Adapters build help from this table.
pub fn definitions() -> &'static [ParamDef] {
    &DEFS
}

const DEFS: &[ParamDef] = &[
    def("resolution", Kind::List, Scope::Job, "FG-01"),
    def("paper", Kind::Name, Scope::Job, "FG-18"),
    def("media-size", Kind::List, Scope::Job, "FG-18"),
    def("fixed-media", Kind::Bool, Scope::Job, "FG-18"),
    def("fit-page", Kind::Bool, Scope::Job, "FG-18"),
    def("fit-page-upscale", Kind::Bool, Scope::Job, "FG-18"),
    def("page-list", Kind::Str, Scope::Job, "FG-18"),
    def("page-box", Kind::Name, Scope::Job, "FG-18"),
    def("copies", Kind::Int, Scope::Job, "FG-18"),
    def("duplex", Kind::Name, Scope::Job, "FG-18"),
    def("n-up", Kind::Int, Scope::Job, "FG-18"),
    def("orientation", Kind::Name, Scope::Job, "FG-18"),
    def("password", Kind::Bytes, Scope::Job, "FG-01"),
    def("quiet", Kind::Bool, Scope::Job, "FG-01"),
    def("halt-on-error", Kind::Bool, Scope::Job, "FG-01"),
    def("halt-on-warning", Kind::Bool, Scope::Job, "FG-01"),
    def("halt-on-security", Kind::Bool, Scope::Job, "FG-19"),
    def("strict", Kind::Bool, Scope::Job, "FG-23"),
    def("repair", Kind::Bool, Scope::Job, "FG-23"),
    def("sandbox", Kind::Name, Scope::Engine, "FG-19"),
    def("max-memory", Kind::Int, Scope::Engine, "FG-19"),
    def("max-time", Kind::Int, Scope::Job, "FG-19"),
    def("max-pages", Kind::Int, Scope::Job, "FG-19"),
    def("language", Kind::Name, Scope::Job, "FG-03"),
    def("default-sink", Kind::Name, Scope::Engine, "FG-01"),
    def("retain-language-state", Kind::Bool, Scope::Engine, "FG-04"),
    def("graphics-antialias", Kind::Int, Scope::Job, "FG-11"),
    def("text-antialias", Kind::Int, Scope::Job, "FG-11"),
    def("antialias-filter", Kind::Name, Scope::Job, "FG-11"),
    def("pixel-format", Kind::Name, Scope::Sink, "FG-15"),
    def("png-level", Kind::Int, Scope::Sink, "FG-15"),
    def("transparent-page", Kind::Bool, Scope::Sink, "FG-15"),
    def("omit-timestamps", Kind::Bool, Scope::Sink, "FG-15"),
    def("pnm-ascii", Kind::Bool, Scope::Sink, "FG-15"),
    def("raw-format", Kind::Name, Scope::Sink, "FG-15"),
    def("raw-endian", Kind::Name, Scope::Sink, "FG-15"),
    def("jpeg-quality", Kind::Int, Scope::Sink, "FG-15"),
    def("multi-page", Kind::Bool, Scope::Sink, "FG-15"),
    def("tiff-compression", Kind::Name, Scope::Sink, "FG-15"),
    def("jpeg-progressive", Kind::Bool, Scope::Sink, "FG-15"),
    def("text-font", Kind::Name, Scope::Job, "FG-10"),
    def("text-size", Kind::Real, Scope::Job, "FG-10"),
    def("text-margin", Kind::Real, Scope::Job, "FG-10"),
    def("text-columns", Kind::Int, Scope::Job, "FG-10"),
    def("text-wrap", Kind::Bool, Scope::Job, "FG-10"),
    def("text-layout", Kind::Name, Scope::Sink, "FG-16"),
    def("text-bom", Kind::Bool, Scope::Sink, "FG-16"),
    def("text-input", Kind::Bool, Scope::Job, "FG-03"),
    def("stroke-adjust", Kind::Name, Scope::Job, "FG-11"),
    def("interpolate", Kind::Bool, Scope::Job, "FG-11"),
    def("band-height", Kind::Int, Scope::Job, "FG-11"),
    def("extract-embedded", Kind::Bool, Scope::Job, "FG-19"),
    def("observe-clock", Kind::Bool, Scope::Job, "FG-19"),
    def("observe-random", Kind::Bool, Scope::Job, "FG-19"),
    def("font-substitution", Kind::Bool, Scope::Job, "FG-14"),
    def("fail-on-missing-font", Kind::Bool, Scope::Job, "FG-14"),
    def("pjl-job-resets-pages", Kind::Bool, Scope::Job, "FG-03"),
    def("eps-empty-page", Kind::Bool, Scope::Job, "FG-05"),
    def("ignore-user-unit", Kind::Bool, Scope::Job, "FG-06"),
    def("resource-path", Kind::List, Scope::Engine, "FG-20"),
    def("font-path", Kind::List, Scope::Engine, "FG-20"),
    def("locale-metric", Kind::Bool, Scope::Engine, "FG-18"),
    def("mcp-timeout", Kind::Int, Scope::Job, "FG-29"),
    def("mcp-log-arguments", Kind::Bool, Scope::Job, "FG-29"),
    def("mcp-errors", Kind::Name, Scope::Job, "FG-29"),
    def("mcp-max-bytes", Kind::Int, Scope::Job, "FG-29"),
    def("image-background", Kind::Str, Scope::Job, "FG-10"),
];

const fn def(name: &'static str, kind: Kind, scope: Scope, group: &'static str) -> ParamDef {
    ParamDef {
        name,
        kind,
        scope,
        group,
        included: true,
    }
}

pub fn find_def(name: &str) -> Option<&'static ParamDef> {
    DEFS.iter().find(|d| d.name == name)
}

fn builtin(name: &str) -> Option<Value> {
    Some(match name {
        "resolution" => Value::List(vec![Value::Real(72.0), Value::Real(72.0)]),
        "paper" => Value::Name("letter".into()),
        "fixed-media" => Value::Bool(false),
        "fit-page" => Value::Bool(false),
        "fit-page-upscale" => Value::Bool(false),
        "page-list" => Value::Str("all".into()),
        "page-box" => Value::Name("media".into()),
        "copies" => Value::Int(1),
        "duplex" => Value::Name("off".into()),
        "n-up" => Value::Int(1),
        "orientation" => Value::Name("as-document".into()),
        "quiet" => Value::Bool(false),
        "halt-on-error" => Value::Bool(false),
        "halt-on-warning" => Value::Bool(false),
        "halt-on-security" => Value::Bool(true),
        "strict" => Value::Bool(false),
        "repair" => Value::Bool(true),
        "sandbox" => Value::Name("enforce".into()),
        "max-memory" => Value::Int(DEFAULT_MAX_MEMORY as i64),
        "max-pages" => Value::Int(DEFAULT_MAX_PAGES as i64),
        "default-sink" => Value::Name("display".into()),
        "retain-language-state" => Value::Bool(false),
        "graphics-antialias" => Value::Int(1),
        "text-antialias" => Value::Int(1),
        "antialias-filter" => Value::Name("triangle".into()),
        "pixel-format" => Value::Name("rgb".into()),
        "png-level" => Value::Int(6),
        "transparent-page" => Value::Bool(false),
        "omit-timestamps" => Value::Bool(false),
        "pnm-ascii" => Value::Bool(false),
        "raw-format" => Value::Name("rgb".into()),
        "raw-endian" => Value::Name("big".into()),
        "jpeg-quality" => Value::Int(75),
        "multi-page" => Value::Bool(true),
        "tiff-compression" => Value::Name("deflate".into()),
        "jpeg-progressive" => Value::Bool(false),
        "text-font" => Value::Name("postscribe-mono".into()),
        "text-size" => Value::Real(10.0),
        "text-margin" => Value::Real(36.0),
        "text-columns" => Value::Int(1),
        "text-wrap" => Value::Bool(true),
        "text-layout" => Value::Name("reading".into()),
        "text-bom" => Value::Bool(false),
        "text-input" => Value::Bool(true),
        "stroke-adjust" => Value::Name("auto".into()),
        "interpolate" => Value::Bool(true),
        "band-height" => Value::Int(0),
        "extract-embedded" => Value::Bool(false),
        "observe-clock" => Value::Bool(false),
        "observe-random" => Value::Bool(false),
        "font-substitution" => Value::Bool(true),
        "fail-on-missing-font" => Value::Bool(false),
        "pjl-job-resets-pages" => Value::Bool(true),
        "eps-empty-page" => Value::Bool(true),
        "ignore-user-unit" => Value::Bool(false),
        "resource-path" => Value::List(vec![]),
        "font-path" => Value::List(vec![]),
        "locale-metric" => Value::Bool(false),
        "mcp-timeout" => Value::Int(30),
        "mcp-log-arguments" => Value::Bool(false),
        "mcp-errors" => Value::Name("fail".into()),
        "mcp-max-bytes" => Value::Int(32 * 1024 * 1024),
        "image-background" => Value::Str("white".into()),
        _ => return None,
    })
}

#[derive(Debug, Clone)]
pub struct Store {
    values: BTreeMap<String, Value>,
}

impl Default for Store {
    fn default() -> Self {
        Self::builtin()
    }
}

impl Store {
    pub fn builtin() -> Self {
        Self {
            values: BTreeMap::new(),
        }
    }

    pub fn get(&self, name: &str) -> Result<Value> {
        if let Some(v) = self.values.get(name) {
            return Ok(v.clone());
        }
        builtin(name).ok_or_else(|| usage("E-param-unset", format!("parameter `{name}` is unset")))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    pub fn get_optional(&self, name: &str) -> Option<Value> {
        self.values
            .get(name)
            .cloned()
            .or_else(|| builtin(name))
    }

    pub fn bool(&self, name: &str) -> Result<bool> {
        self.get(name)?.as_bool()
    }

    pub fn int(&self, name: &str) -> Result<i64> {
        self.get(name)?.as_int()
    }

    pub fn real(&self, name: &str) -> Result<f64> {
        self.get(name)?.as_real()
    }

    pub fn name(&self, name: &str) -> Result<String> {
        match self.get(name)? {
            Value::Name(v) | Value::Str(v) => Ok(v),
            _ => Err(usage("E-param-type", format!("`{name}` is not a name"))),
        }
    }

    /// Later values replace earlier ones of the same name.
    pub fn set(&mut self, name: &str, value: Value) -> Result<()> {
        let def = find_def(name)
            .ok_or_else(|| usage("E-param-unknown", format!("unknown parameter `{name}`")))?;
        if def.kind != value.kind() && !(def.kind == Kind::Real && matches!(value, Value::Int(_)))
        {
            // Allow an integer where a real list element is checked separately.
            if !(def.kind == Kind::Name && matches!(value, Value::Str(_)))
                && !(def.kind == Kind::Str && matches!(value, Value::Name(_)))
                && !(def.kind == Kind::Bytes && matches!(value, Value::Str(_)))
            {
                return Err(usage(
                    "E-param-type",
                    format!("parameter `{name}` has the wrong type"),
                ));
            }
        }
        let value = coerce(def.kind, value)?;
        self.values.insert(name.to_string(), value);
        Ok(())
    }

    pub fn set_text(&mut self, name: &str, text: &str) -> Result<()> {
        let def = find_def(name)
            .ok_or_else(|| usage("E-param-unknown", format!("unknown parameter `{name}`")))?;
        let value = parse_as(def.kind, text)?;
        self.values.insert(name.to_string(), value);
        Ok(())
    }

    pub fn overlay(&mut self, other: &Store) {
        for (k, v) in &other.values {
            self.values.insert(k.clone(), v.clone());
        }
    }

    pub fn resolution(&self) -> Result<(f64, f64)> {
        match &self.get("resolution")? {
            Value::List(items) if items.len() == 1 => {
                let v = items[0].as_real()?;
                Ok((v, v))
            }
            Value::List(items) if items.len() == 2 => {
                Ok((items[0].as_real()?, items[1].as_real()?))
            }
            _ => Err(usage("E-param-type", "resolution is X or X,Y")),
        }
    }

    pub fn secrets(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if let Some(Value::Bytes(b)) = self.values.get("password") {
            if !b.is_empty() {
                out.push(b.clone());
            }
        }
        out
    }
}

fn coerce(kind: Kind, value: Value) -> Result<Value> {
    Ok(match (kind, value) {
        (Kind::Name, Value::Str(s)) => Value::Name(s),
        (Kind::Str, Value::Name(s)) => Value::Str(s),
        (Kind::Bytes, Value::Str(s)) => Value::Bytes(s.into_bytes()),
        (Kind::Real, Value::Int(i)) => Value::Real(i as f64),
        (_, other) => other,
    })
}

pub fn parse_as(kind: Kind, text: &str) -> Result<Value> {
    match kind {
        Kind::Bool => match text {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(usage("E-param-type", format!("expected true or false, got `{text}`"))),
        },
        Kind::Int => text
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| usage("E-param-type", format!("expected an integer, got `{text}`"))),
        Kind::Real => text
            .parse::<f64>()
            .map(Value::Real)
            .map_err(|_| usage("E-param-type", format!("expected a real, got `{text}`"))),
        Kind::Name => Ok(Value::Name(text.to_string())),
        Kind::Str => Ok(Value::Str(text.to_string())),
        Kind::Bytes => Ok(Value::Bytes(text.as_bytes().to_vec())),
        Kind::List => {
            let items = if text.trim_start().starts_with('[') {
                parse_list_literal(text)?
            } else {
                text.split(',')
                    .map(|part| parse_atom(part.trim()))
                    .collect::<Result<Vec<_>>>()?
            };
            Ok(Value::List(items))
        }
    }
}

fn parse_atom(text: &str) -> Result<Value> {
    if text == "true" {
        Ok(Value::Bool(true))
    } else if text == "false" {
        Ok(Value::Bool(false))
    } else if let Ok(i) = text.parse::<i64>() {
        Ok(Value::Int(i))
    } else if text.contains('.') {
        text.parse::<f64>()
            .map(Value::Real)
            .map_err(|_| usage("E-param-type", format!("bad number `{text}`")))
    } else if let Some(s) = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Ok(Value::Str(s.to_string()))
    } else {
        Ok(Value::Name(text.to_string()))
    }
}

fn parse_list_literal(text: &str) -> Result<Vec<Value>> {
    let inner = text
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| usage("E-param-type", "expected a list"))?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    inner
        .split(',')
        .map(|part| parse_atom(part.trim()))
        .collect()
}

/// A site file is a small assignment language, not a general document format.
/// `sandbox = off` is rejected here. Turning the sandbox off is a command-line
/// or API flag for that process.
pub fn apply_site(store: &mut Store, text: &str) -> Result<()> {
    let mut section = String::new();
    for (lineno, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = name.trim().to_string();
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| usage("E-config", format!("line {}: expected key = value", lineno + 1)))?;
        let key = key.trim();
        let value = value.trim();
        let full = if section == "parameters" || section.is_empty() {
            key.to_string()
        } else {
            format!("{section}.{key}")
        };
        if (key == "sandbox" || full.ends_with(".sandbox")) && is_off(value) {
            return Err(usage(
                "E-sandbox-config",
                "sandbox = off is not allowed in a site file",
            ));
        }
        if key == "default-sink" || key == "paper" || find_def(key).is_some() {
            store.set_text(key, unquote(value))?;
        } else if key == "resource-path" || key == "font-path" {
            store.set_text(key, value)?;
        } else {
            return Err(usage(
                "E-param-unknown",
                format!("unknown site key `{full}`"),
            ));
        }
    }
    Ok(())
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '#' if !in_str => return &line[..i],
            _ => {}
        }
    }
    line
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(value)
}

fn is_off(value: &str) -> bool {
    let v = unquote(value);
    v == "off" || v == "false"
}

/// Environment overrides a site file. Sandbox off is still rejected.
pub fn apply_env(store: &mut Store, env: &[(String, String)]) -> Result<()> {
    for (key, value) in env {
        match key.as_str() {
            "POSTSCRIBE_PAPER" => store.set_text("paper", value)?,
            "POSTSCRIBE_DEFAULT_SINK" => store.set_text("default-sink", value)?,
            "POSTSCRIBE_RESOURCE_PATH" => {
                let items = std::env::split_paths(value)
                    .map(|p| Value::Str(p.to_string_lossy().into_owned()))
                    .collect();
                store.set("resource-path", Value::List(items))?;
            }
            "POSTSCRIBE_FONT_PATH" => {
                let items = std::env::split_paths(value)
                    .map(|p| Value::Str(p.to_string_lossy().into_owned()))
                    .collect();
                store.set("font-path", Value::List(items))?;
            }
            "POSTSCRIBE_FONTMAP" | "POSTSCRIBE_CID_FALLBACK_PATH" | "POSTSCRIBE_CID_FALLBACK_FONT"
            | "POSTSCRIBE_CONFIG" | "POSTSCRIBE_MCP_CONFIG" => {
                // Recorded for the layers that consume them. Not a free parameter.
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_shared_parameters() {
        crate::covers!("SHR-003", "FG01-REQ-005", "FG01-REQ-006", "FG01-REQ-007", "FG02-REQ-010");
    }

    #[test]
    fn later_set_replaces_earlier() {
        let mut s = Store::builtin();
        s.set_text("quiet", "true").unwrap();
        s.set_text("quiet", "false").unwrap();
        assert!(!s.bool("quiet").unwrap());
    }

    #[test]
    fn unknown_name_is_usage() {
        let mut s = Store::builtin();
        let err = s.set_text("not-a-real-parameter", "1").unwrap_err();
        assert_eq!(err.class, crate::error::Class::Usage);
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn site_then_env_then_overlay() {
        let mut site = Store::builtin();
        apply_site(&mut site, "paper = \"a4\"\nquiet = true\n").unwrap();
        apply_env(
            &mut site,
            &[("POSTSCRIBE_PAPER".into(), "legal".into())],
        )
        .unwrap();
        assert_eq!(site.name("paper").unwrap(), "legal");
        let mut cli = Store::builtin();
        cli.set_text("paper", "tabloid").unwrap();
        site.overlay(&cli);
        assert_eq!(site.name("paper").unwrap(), "tabloid");
        assert!(site.bool("quiet").unwrap());
    }

    #[test]
    fn site_cannot_turn_sandbox_off() {
        let mut s = Store::builtin();
        let err = apply_site(&mut s, "sandbox = \"off\"\n").unwrap_err();
        assert_eq!(err.code, "E-sandbox-config");
        let err = apply_site(&mut s, "[parameters]\nsandbox = off\n").unwrap_err();
        assert_eq!(err.code, "E-sandbox-config");
    }

    #[test]
    fn definitions_list_group_and_default() {
        let paper = find_def("paper").unwrap();
        assert_eq!(paper.group, "FG-18");
        assert!(paper.included);
        assert_eq!(Store::builtin().name("sandbox").unwrap(), "enforce");
        assert_eq!(Store::builtin().int("graphics-antialias").unwrap(), 1);
        assert!(definitions().len() > 20);
    }
}
