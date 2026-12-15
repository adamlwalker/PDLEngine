//! The `postscribe` program. It fills a job description and calls the library.

use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;

use crate::engine::{Engine, Input, JobDesc, OutputDest};
use crate::error::Class;
use crate::param::Store;
use crate::{FEATURE_GROUPS, SINKS, SPEC_REVISION, VERSION};

/// Runs the `postscribe` process and returns the exit status.
pub fn run_process() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdin = Vec::new();
    let terminal = io::stdin().is_terminal();
    if !terminal {
        let _ = io::stdin().read_to_end(&mut stdin);
    }
    let env: Vec<(String, String)> = std::env::vars().collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = execute(&args, terminal, &stdin, &env, &mut stdout, &mut stderr);
    let _ = io::stdout().write_all(&stdout);
    let _ = io::stderr().write_all(&stderr);
    code
}

pub(crate) fn execute(
    args: &[String],
    stdin_is_terminal: bool,
    stdin: &[u8],
    env: &[(String, String)],
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
) -> i32 {
    match execute_inner(args, stdin_is_terminal, stdin, env, stdout, stderr) {
        Ok(code) => code,
        Err(err) => {
            let _ = writeln!(stderr, "postscribe: {err}");
            err.exit_code()
        }
    }
}

fn execute_inner(
    args: &[String],
    stdin_is_terminal: bool,
    stdin: &[u8],
    env: &[(String, String)],
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
) -> crate::error::Result<i32> {
    if args.first().map(String::as_str) == Some("mcp") {
        return mcp_command(args, env, stdout, stderr);
    }
    let parsed = parse(args)?;
    if parsed.help {
        let _ = write!(stdout, "{}", help_text());
        return Ok(0);
    }
    if parsed.version {
        let _ = write!(stdout, "{}", version_text());
        return Ok(0);
    }
    if args.is_empty() && stdin_is_terminal {
        let _ = write!(stderr, "{}", help_text());
        return Ok(Class::Usage.exit_code());
    }

    let mut builder = Engine::builder();
    if let Some(path) = config_path(env) {
        if path.exists() {
            let text = fs::read_to_string(&path).map_err(|err| crate::error::io("E-config", err.to_string()))?;
            builder.apply_site(&text)?;
        }
    }
    builder.apply_env(env)?;
    for (name, value) in &parsed.sets {
        if name == "sandbox" && value == "off" && !parsed.sandbox_off {
            // `--set sandbox=off` is an explicit command-line assignment.
        }
        builder.set(name, value)?;
    }
    let mut engine = builder.build();
    let mut job = JobDesc {
        inputs: Vec::new(),
        sink: if let Some(name) = parsed.sink.clone() {
            name
        } else if parsed.output.is_some() {
            crate::DEFAULT_SINK_WITH_OUTPUT.into()
        } else {
            engine.get("default-sink")?.as_name()?.to_string()
        },
        output: match &parsed.output {
            Some(template) => OutputDest::Template(template.clone()),
            None => OutputDest::Memory,
        },
        overlay: Store::builtin(),
        allow_sandbox_off: parsed.sandbox_off || parsed.sets.iter().any(|(k, v)| k == "sandbox" && v == "off"),
        read_extra: parsed.permit_read.iter().map(PathBuf::from).collect(),
        write_extra: parsed.permit_write.iter().map(PathBuf::from).collect(),
        cancel: crate::engine::CancelToken::new(),
    };
    // Command-line parameters override the engine store for this job.
    for (name, value) in &parsed.sets {
        job.overlay.set_text(name, value)?;
    }
    if let Some(bytes) = &parsed.password {
        job.overlay.set("password", crate::param::Value::Bytes(bytes.clone()))?;
    }
    if parsed.output.is_some() && parsed.sink.is_none() && !job.overlay.contains("graphics-antialias") {
        // The png sink's command-line default antialiasing is 4. Exact tests set it back to 1.
        job.overlay.set_text("graphics-antialias", "4")?;
    }
    if let Some(code) = &parsed.eval {
        job.inputs.push(Input::Bytes { name: "eval".into(), data: format!("%!PS\n{code}\n").into_bytes() });
    }
    if parsed.inputs.is_empty() && parsed.eval.is_none() {
        if stdin_is_terminal {
            let _ = write!(stderr, "{}", help_text());
            return Ok(Class::Usage.exit_code());
        }
        job.inputs.push(Input::Bytes { name: "-".into(), data: stdin.to_vec() });
    }
    for input in &parsed.inputs {
        if input == "-" {
            job.inputs.push(Input::Bytes { name: "-".into(), data: stdin.to_vec() });
        } else {
            job.inputs.push(Input::Path(PathBuf::from(input)));
            job.read_extra.push(PathBuf::from(input));
        }
    }
    if let Some(template) = &parsed.output {
        if template != "-" {
            job.write_extra.push(PathBuf::from(template));
        }
    }
    let report = engine.run(job)?;
    if parsed.output.is_none() {
        for page in &report.pages {
            let _ = writeln!(stderr, "page {} {}x{}", page.index, page.width, page.height);
        }
    }
    if !parsed.quiet {
        for warning in &report.warnings {
            let _ = writeln!(stderr, "postscribe: {}: {}", warning.code, warning.message);
        }
    }
    stdout.extend_from_slice(&report.stdout);
    if parsed.halt_on_warning && !report.warnings.is_empty() {
        return Ok(Class::Language.exit_code());
    }
    Ok(0)
}

fn config_path(env: &[(String, String)]) -> Option<PathBuf> {
    env.iter().find(|(k, _)| k == "POSTSCRIBE_CONFIG").map(|(_, v)| PathBuf::from(v))
}

struct Parsed {
    help: bool,
    version: bool,
    inputs: Vec<String>,
    eval: Option<String>,
    sink: Option<String>,
    output: Option<String>,
    sets: Vec<(String, String)>,
    permit_read: Vec<String>,
    permit_write: Vec<String>,
    password: Option<Vec<u8>>,
    sandbox_off: bool,
    quiet: bool,
    halt_on_warning: bool,
}

fn parse(args: &[String]) -> crate::error::Result<Parsed> {
    let mut parsed = Parsed {
        help: false,
        version: false,
        inputs: Vec::new(),
        eval: None,
        sink: None,
        output: None,
        sets: Vec::new(),
        permit_read: Vec::new(),
        permit_write: Vec::new(),
        password: None,
        sandbox_off: false,
        quiet: false,
        halt_on_warning: false,
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            parsed.inputs.extend(args[i + 1..].iter().cloned());
            break;
        }
        if arg == "-h" || arg == "--help" {
            parsed.help = true;
        } else if arg == "--version" {
            parsed.version = true;
        } else if arg == "-" {
            parsed.inputs.push("-".into());
        } else if let Some(rest) = arg.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (rest.to_string(), None),
            };
            let value = |i: &mut usize| -> crate::error::Result<String> {
                if let Some(v) = &inline {
                    Ok(v.clone())
                } else {
                    *i += 1;
                    args.get(*i).cloned().ok_or_else(|| crate::error::usage("E-usage", format!("--{name} needs a value")))
                }
            };
            match name.as_str() {
                "input" => parsed.inputs.push(value(&mut i)?),
                "sink" => parsed.sink = Some(value(&mut i)?),
                "output" => parsed.output = Some(value(&mut i)?),
                "resolution" => parsed.sets.push(("resolution".into(), value(&mut i)?)),
                "paper" => parsed.sets.push(("paper".into(), value(&mut i)?)),
                "media-size" => parsed.sets.push(("media-size".into(), value(&mut i)?)),
                "pages" => parsed.sets.push(("page-list".into(), value(&mut i)?)),
                "language" => parsed.sets.push(("language".into(), value(&mut i)?)),
                "max-memory" => parsed.sets.push(("max-memory".into(), value(&mut i)?)),
                "max-time" => parsed.sets.push(("max-time".into(), value(&mut i)?)),
                "sandbox" => {
                    let v = value(&mut i)?;
                    if v == "off" {
                        parsed.sandbox_off = true;
                    }
                    parsed.sets.push(("sandbox".into(), v));
                }
                "password" => parsed.password = Some(value(&mut i)?.into_bytes()),
                "password-file" => {
                    let path = value(&mut i)?;
                    let mut bytes = fs::read(&path).map_err(|err| crate::error::io("E-password-file", err.to_string()))?;
                    if bytes.last() == Some(&b'\n') {
                        bytes.pop();
                        if bytes.last() == Some(&b'\r') {
                            bytes.pop();
                        }
                    }
                    parsed.password = Some(bytes);
                }
                "permit-read" => parsed.permit_read.push(value(&mut i)?),
                "permit-write" => parsed.permit_write.push(value(&mut i)?),
                "set" => {
                    let raw = value(&mut i)?;
                    let (k, v) = raw.split_once('=').ok_or_else(|| {
                        crate::error::usage("E-usage", "--set expects NAME=VALUE")
                    })?;
                    parsed.sets.push((k.to_string(), v.to_string()));
                }
                "eval" => parsed.eval = Some(value(&mut i)?),
                "fixed-media" => parsed.sets.push(("fixed-media".into(), "true".into())),
                "fit-page" => parsed.sets.push(("fit-page".into(), "true".into())),
                "quiet" => {
                    parsed.quiet = true;
                    parsed.sets.push(("quiet".into(), "true".into()));
                }
                "halt-on-error" => parsed.sets.push(("halt-on-error".into(), "true".into())),
                "halt-on-warning" => {
                    parsed.halt_on_warning = true;
                    parsed.sets.push(("halt-on-warning".into(), "true".into()));
                }
                "strict" => {
                    parsed.sets.push(("strict".into(), "true".into()));
                    parsed.sets.push(("halt-on-error".into(), "true".into()));
                    parsed.sets.push(("repair".into(), "false".into()));
                }
                "repair" => parsed.sets.push(("repair".into(), "true".into())),
                other => {
                    return Err(crate::error::usage("E-usage", format!("unknown option --{other}")));
                }
            }
        } else if arg.starts_with('-') {
            return Err(crate::error::usage("E-usage", format!("unknown option {arg}")));
        } else {
            parsed.inputs.push(arg.clone());
        }
        i += 1;
    }
    Ok(parsed)
}

/// Command summary. The README Usage section must list the same flags and subcommands.
pub fn help_text() -> String {
    let mut sinks = SINKS.join(", ");
    if sinks.is_empty() {
        sinks = "(none)".into();
    }
    let groups = FEATURE_GROUPS.join(", ");
    format!(
        "\
postscribe {VERSION} — read a page description and paint it

Usage: postscribe [options] [files...]

Options:
  -h, --help                 Show this help and exit 0
  --version                  Print version, specification revision, and feature groups
  --sink NAME                Output sink ({sinks}). Default is png when --output is set,
                             otherwise display
  --output TEMPLATE          Output path. {{page}} is the emitted index, {{source}} is the
                             original page. page-list=even on a four-page file emits two
                             pages: {{page}} is 1 then 2, {{source}} is 2 then 4
  --resolution N or X,Y      Default 72,72 dpi
  --paper NAME               letter, legal, tabloid, ledger, a3, a4, a5, b5, executive
  --media-size W,H           Page size in points
  --pages SPEC               1,3-5,8 or even or odd
  --language NAME            Force a front end. A mismatch is an error, not a retry
  --password VALUE           Password. Process arguments are visible to other users on many hosts
  --password-file PATH       Read the password from a file and strip one trailing newline
  --sandbox MODE             enforce (default) or off. off is ignored in a site file
  --permit-read PATH         Extra read grant. A trailing separator grants a directory
  --permit-write PATH        Extra write grant
  --set NAME=VALUE           Set a parameter. Repeat to replace
  --eval CODE                Run CODE as PostScript
  --quiet                    Suppress informational messages, not errors
  --strict                   Reject repairs
  --fixed-media              Job media wins over the document page size
  --fit-page                 Scale the page uniformly onto the job media
  --input PATH               Another input. Repeatable. - reads standard input
  --max-memory BYTES         Memory cap for rasters and decodes. Default 268435456
  --max-time SECONDS         Stored. This build does not enforce it
  --repair                   Allow repairs. This is the default
  --halt-on-error            Stop the job on the first error
  --halt-on-warning          Exit 6 when the job issued a warning

postscribe mcp list-servers
postscribe mcp list-tools SERVER
postscribe mcp call SERVER TOOL --json ARGS
The MCP server list is POSTSCRIBE_MCP_CONFIG. HTTP MCP returns E-mcp-http.

Feature groups: {groups}
Specification: {SPEC_REVISION}
"
    )
}

fn mcp_command(
    args: &[String],
    env: &[(String, String)],
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
) -> crate::error::Result<i32> {
    let mut builder = Engine::builder();
    if let Some((_, path)) = env.iter().find(|(key, _)| key == "POSTSCRIBE_MCP_CONFIG") {
        let text = fs::read_to_string(path).map_err(|err| crate::error::io("E-mcp-config", err.to_string()))?;
        builder.apply_mcp_config(&text)?;
    }
    let mut engine = builder.build();
    match args.get(1).map(String::as_str) {
        Some("list-servers") => {
            for (name, transport) in engine.mcp_list_servers() {
                let _ = writeln!(stdout, "{name}\t{transport}");
            }
            Ok(0)
        }
        Some("list-tools") => {
            let server = args.get(2).ok_or_else(|| crate::error::usage("E-usage", "mcp list-tools SERVER"))?;
            for tool in engine.mcp_list_tools(server)? {
                let _ = writeln!(stdout, "{tool}");
            }
            let _ = stderr;
            Ok(0)
        }
        Some("call") => {
            let server = args.get(2).ok_or_else(|| crate::error::usage("E-usage", "mcp call SERVER TOOL"))?;
            let tool = args.get(3).ok_or_else(|| crate::error::usage("E-usage", "mcp call SERVER TOOL"))?;
            let mut json_args = "{}".to_string();
            let mut i = 4;
            while i < args.len() {
                if args[i] == "--json" {
                    json_args = args.get(i + 1).cloned().unwrap_or_else(|| "{}".into());
                }
                i += 1;
            }
            let arguments = crate::mcp::Json::parse(&json_args).map_err(|err| crate::error::usage("E-mcp-json", err))?;
            let value = engine.mcp_call_tool(server, tool, arguments)?;
            let _ = writeln!(stdout, "{value}");
            Ok(0)
        }
        _ => Err(crate::error::usage(
            "E-usage",
            "mcp commands: list-servers, list-tools SERVER, call SERVER TOOL --json ARGS",
        )),
    }
}

pub(crate) fn version_text() -> String {
    format!(
        "postscribe {VERSION}\nspec {SPEC_REVISION}\ngroups {}\n",
        FEATURE_GROUPS.join(" ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_cli() {
        crate::covers!(
            "FG01-REQ-001",
            "FG01-REQ-002",
            "FG01-REQ-003",
            "FG01-REQ-004",
            "FG01-REQ-010",
            "FG01-REQ-011",
            "FG01-REQ-012",
            "FG18-REQ-011"
        );
    }

    #[test]
    fn help_and_version_do_not_parse_a_document() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(&["--help".into()], true, b"", &[], &mut out, &mut err);
        assert_eq!(code, 0);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("png"));
        assert!(text.contains("FG-01"));
        assert!(text.contains("visible to other users"));
        assert!(text.contains("{source} is 2 then 4") || text.contains("source}} is 2 then 4"));
        let mut out = Vec::new();
        let code = execute(&["--version".into()], true, b"", &[], &mut out, &mut err);
        assert_eq!(code, 0);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(VERSION));
        assert!(text.contains("FG-19"));
    }

    #[test]
    fn no_args_on_a_terminal_is_usage() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(&[], true, b"", &[], &mut out, &mut err);
        assert_eq!(code, 2);
        assert!(out.is_empty());
        assert!(!err.is_empty());
    }

    #[test]
    fn pipe_with_no_args_reads_stdin_as_postscript() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(
            &["--media-size".into(), "72,72".into(), "--set".into(), "graphics-antialias=1".into()],
            false,
            b"%!PS\n1 0 0 setrgbcolor 0 0 72 72 rectfill showpage\n",
            &[],
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
    }

    #[test]
    fn mcp_list_servers_prints_no_token() {
        let dir = std::env::temp_dir().join(format!("postscribe-mcp-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("mcp.conf");
        std::fs::write(
            &config,
            "[server demo]\ntransport = stdio\ncommand = /bin/echo\ntoken = super-secret-token\n",
        )
        .unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(
            &["mcp".into(), "list-servers".into()],
            true,
            b"",
            &[("POSTSCRIBE_MCP_CONFIG".into(), config.display().to_string())],
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("demo\tstdio"));
        assert!(!text.contains("super-secret-token"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_option_is_usage() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(&["--not-a-flag".into()], true, b"", &[], &mut out, &mut err);
        assert_eq!(code, 2);
    }
}
