//! PostScript front end. Painting goes to the graphics model.
//! Content streams from PDF do not come through here.

use crate::error::{language, limit, security, Result};
use crate::graphics::{Canvas, FillRule, LineCap, LineJoin};
use crate::limits::{EXEC_DEPTH, STACK_DEPTH};
use crate::sandbox::Policy;
use crate::warning::Warning;

#[derive(Clone)]
enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    Lit(String),
    Str(Vec<u8>),
    Proc(Vec<Obj>),
    Font(String, f64),
}

pub trait Host {
    fn emit(&mut self, canvas: &Canvas, source_page: u32) -> Result<()>;
    fn should_paint(&self, source_page: u32) -> bool;
    fn read_file(&mut self, path: &str) -> Result<Vec<u8>>;
    fn write_file(&mut self, path: &str, bytes: &[u8]) -> Result<()>;
    fn stdout(&mut self, bytes: &[u8]) -> Result<()>;
    fn warn(&mut self, warning: Warning);
    fn cancelled(&self) -> Result<()>;
}

struct Vm {
    stack: Vec<Obj>,
    user: Vec<(String, Obj)>,
    depth: usize,
    page: u32,
    shown: u32,
    eps: bool,
}

pub fn run(bytes: &[u8], canvas: &mut Canvas, host: &mut dyn Host, eps: bool, eps_empty: bool) -> Result<()> {
    let mut vm = Vm {
        stack: Vec::new(),
        user: Vec::new(),
        depth: 0,
        page: 0,
        shown: 0,
        eps,
    };
    let mut parser = Parser { b: bytes, i: 0 };
    let mut steps = 0usize;
    loop {
        match step_one(&mut parser, canvas, host, &mut vm) {
            Ok(true) => {}
            Ok(false) => break,
            Err(err) if err.code == "E-ps-quit" => break,
            Err(err) => return Err(err),
        }
        steps += 1;
        if steps % 1024 == 0 {
            host.cancelled()?;
        }
    }
    if eps && vm.shown == 0 && (canvas.marked || eps_empty) {
        vm.page += 1;
        if host.should_paint(vm.page) {
            host.emit(canvas, vm.page)?;
        }
    }
    Ok(())
}

fn step_one(parser: &mut Parser, canvas: &mut Canvas, host: &mut dyn Host, vm: &mut Vm) -> Result<bool> {
    let Some(obj) = parser.next_obj()? else {
        return Ok(false);
    };
    exec(obj, canvas, host, vm)?;
    Ok(true)
}

fn exec(obj: Obj, canvas: &mut Canvas, host: &mut dyn Host, vm: &mut Vm) -> Result<()> {
    match obj {
        Obj::Name(name) => {
            if let Some(value) = vm.user.iter().rev().find(|(k, _)| k == &name).map(|(_, v)| v.clone()) {
                return invoke(value, canvas, host, vm);
            }
            if is_builtin(&name) {
                return op(&name, canvas, host, vm);
            }
            Err(language("E-ps-undefined", format!("undefined name {name}")))
        }
        other => push(vm, other),
    }
}

fn invoke(obj: Obj, canvas: &mut Canvas, host: &mut dyn Host, vm: &mut Vm) -> Result<()> {
    match obj {
        Obj::Proc(body) => {
            vm.depth += 1;
            if vm.depth > EXEC_DEPTH {
                return Err(limit("E-ps-limitcheck", "exec recursion"));
            }
            for item in body {
                exec(item, canvas, host, vm)?;
            }
            vm.depth -= 1;
            Ok(())
        }
        Obj::Name(name) => exec(Obj::Name(name), canvas, host, vm),
        other => push(vm, other),
    }
}

fn push(vm: &mut Vm, obj: Obj) -> Result<()> {
    if vm.stack.len() >= STACK_DEPTH {
        return Err(limit("E-ps-stackoverflow", "operand stack is full"));
    }
    vm.stack.push(obj);
    Ok(())
}

fn pop(vm: &mut Vm) -> Result<Obj> {
    vm.stack
        .pop()
        .ok_or_else(|| language("E-ps-stackunderflow", "operand stack is empty"))
}

fn num(obj: &Obj) -> Result<f64> {
    match obj {
        Obj::Int(v) => Ok(*v as f64),
        Obj::Real(v) => Ok(*v),
        _ => Err(language("E-ps-typecheck", "expected a number")),
    }
}

fn is_builtin(name: &str) -> bool {
    matches!(
        name,
        "add" | "sub" | "mul" | "div" | "idiv" | "neg" | "dup" | "exch" | "pop" | "eq" | "ne"
            | "def" | "if" | "ifelse" | "repeat" | "moveto" | "lineto" | "rlineto" | "curveto"
            | "closepath" | "newpath" | "stroke" | "fill" | "eofill" | "rectfill" | "setrgbcolor"
            | "setgray" | "setlinewidth" | "setlinecap" | "setlinejoin" | "gsave" | "grestore"
            | "translate" | "scale" | "rotate" | "showpage" | "findfont" | "scalefont" | "setfont"
            | "show" | "print" | "=" | "file" | "quit" | "setsystemparam"
    )
}

fn op(name: &str, canvas: &mut Canvas, host: &mut dyn Host, vm: &mut Vm) -> Result<()> {
    match name {
        "add" | "sub" | "mul" | "div" | "idiv" => arith(name, vm),
        "neg" => {
            let a = num(&pop(vm)?)?;
            push(vm, Obj::Real(-a))
        }
        "dup" => {
            let a = pop(vm)?;
            push(vm, a.clone())?;
            push(vm, a)
        }
        "exch" => {
            let b = pop(vm)?;
            let a = pop(vm)?;
            push(vm, b)?;
            push(vm, a)
        }
        "pop" => {
            pop(vm)?;
            Ok(())
        }
        "eq" | "ne" => {
            let b = pop(vm)?;
            let a = pop(vm)?;
            let eq = objs_eq(&a, &b);
            push(vm, Obj::Bool(if name == "eq" { eq } else { !eq }))
        }
        "def" => {
            let value = pop(vm)?;
            let key = match pop(vm)? {
                Obj::Lit(n) | Obj::Name(n) => n,
                _ => return Err(language("E-ps-typecheck", "def expects a name")),
            };
            vm.user.push((key, value));
            Ok(())
        }
        "if" => {
            let proc = pop(vm)?;
            let cond = expect_bool(pop(vm)?)?;
            if cond { invoke(proc, canvas, host, vm) } else { Ok(()) }
        }
        "ifelse" => {
            let no = pop(vm)?;
            let yes = pop(vm)?;
            let cond = expect_bool(pop(vm)?)?;
            invoke(if cond { yes } else { no }, canvas, host, vm)
        }
        "repeat" => {
            let proc = pop(vm)?;
            let n = match pop(vm)? {
                Obj::Int(v) if v >= 0 => v as usize,
                _ => return Err(language("E-ps-rangecheck", "repeat count")),
            };
            for _ in 0..n {
                host.cancelled()?;
                invoke(proc.clone(), canvas, host, vm)?;
            }
            Ok(())
        }
        "moveto" => {
            let y = num(&pop(vm)?)?;
            let x = num(&pop(vm)?)?;
            canvas.new_path();
            canvas.move_to(x, y)
        }
        "lineto" => {
            let y = num(&pop(vm)?)?;
            let x = num(&pop(vm)?)?;
            canvas.line_to(x, y)
        }
        "rlineto" => {
            let y = num(&pop(vm)?)?;
            let x = num(&pop(vm)?)?;
            let p = canvas.current_point()?;
            canvas.line_to(p.x + x, p.y + y)
        }
        "curveto" => {
            let y3 = num(&pop(vm)?)?;
            let x3 = num(&pop(vm)?)?;
            let y2 = num(&pop(vm)?)?;
            let x2 = num(&pop(vm)?)?;
            let y1 = num(&pop(vm)?)?;
            let x1 = num(&pop(vm)?)?;
            canvas.curve_to(x1, y1, x2, y2, x3, y3)
        }
        "closepath" => canvas.close_path(),
        "newpath" => {
            canvas.new_path();
            Ok(())
        }
        "stroke" => canvas.stroke(),
        "fill" => canvas.fill(FillRule::NonZero),
        "eofill" => canvas.fill(FillRule::EvenOdd),
        "rectfill" => {
            let h = num(&pop(vm)?)?;
            let w = num(&pop(vm)?)?;
            let y = num(&pop(vm)?)?;
            let x = num(&pop(vm)?)?;
            canvas.rectangle(x, y, w, h)?;
            canvas.fill(FillRule::NonZero)
        }
        "setrgbcolor" => {
            let b = num(&pop(vm)?)?;
            let g = num(&pop(vm)?)?;
            let r = num(&pop(vm)?)?;
            canvas.set_fill_rgb(r, g, b);
            canvas.set_stroke_rgb(r, g, b);
            Ok(())
        }
        "setgray" => {
            let g = num(&pop(vm)?)?;
            canvas.set_fill_gray(g);
            canvas.set_stroke_rgb(g, g, g);
            Ok(())
        }
        "setlinewidth" => {
            canvas.set_line_width(num(&pop(vm)?)?);
            Ok(())
        }
        "setlinecap" => {
            canvas.set_cap(match pop(vm)? {
                Obj::Int(0) => LineCap::Butt,
                Obj::Int(1) => LineCap::Round,
                Obj::Int(2) => LineCap::Square,
                _ => return Err(language("E-ps-rangecheck", "line cap")),
            });
            Ok(())
        }
        "setlinejoin" => {
            canvas.set_join(match pop(vm)? {
                Obj::Int(0) => LineJoin::Miter,
                Obj::Int(1) => LineJoin::Round,
                Obj::Int(2) => LineJoin::Bevel,
                _ => return Err(language("E-ps-rangecheck", "line join")),
            });
            Ok(())
        }
        "gsave" => canvas.save(),
        "grestore" => canvas.restore(),
        "translate" => {
            let y = num(&pop(vm)?)?;
            let x = num(&pop(vm)?)?;
            canvas.translate(x, y);
            Ok(())
        }
        "scale" => {
            let y = num(&pop(vm)?)?;
            let x = num(&pop(vm)?)?;
            canvas.scale(x, y);
            Ok(())
        }
        "rotate" => {
            canvas.rotate(num(&pop(vm)?)?);
            Ok(())
        }
        "showpage" => {
            if vm.eps && vm.shown >= 1 {
                return Err(limit("E-ps-limitcheck", "an EPS file emits one page"));
            }
            vm.page += 1;
            vm.shown += 1;
            if host.should_paint(vm.page) {
                host.emit(canvas, vm.page)?;
            }
            canvas.erase_page();
            Ok(())
        }
        "findfont" => {
            let name = match pop(vm)? {
                Obj::Lit(n) | Obj::Name(n) => n,
                Obj::Str(b) => String::from_utf8_lossy(&b).into_owned(),
                _ => return Err(language("E-ps-typecheck", "findfont expects a name")),
            };
            let face = if crate::fonts::is_known(&name) {
                crate::fonts::canonical(&name).to_string()
            } else {
                host.warn(Warning::new(
                    "W-font-substituted",
                    format!("{name} was replaced by postscribe-mono"),
                ));
                "postscribe-mono".into()
            };
            push(vm, Obj::Font(face, 1.0))
        }
        "scalefont" => {
            let size = num(&pop(vm)?)?;
            match pop(vm)? {
                Obj::Font(name, _) => push(vm, Obj::Font(name, size)),
                _ => Err(language("E-ps-typecheck", "scalefont expects a font")),
            }
        }
        "setfont" => {
            match pop(vm)? {
                Obj::Font(name, size) => {
                    canvas.set_font_name(&name);
                    canvas.set_font_size(size);
                }
                _ => return Err(language("E-ps-typecheck", "setfont expects a font")),
            }
            Ok(())
        }
        "show" => {
            let text = match pop(vm)? {
                Obj::Str(b) => String::from_utf8_lossy(&b).into_owned(),
                _ => return Err(language("E-ps-typecheck", "show expects a string")),
            };
            if canvas.current_point().is_err() {
                canvas.move_to(0.0, 0.0)?;
            }
            canvas.show_text(&text)
        }
        "print" => {
            let bytes = match pop(vm)? {
                Obj::Str(b) => b,
                other => format!("{other:?}").into_bytes(),
            };
            host.stdout(&bytes)
        }
        "=" => {
            let obj = pop(vm)?;
            host.stdout(format!("{obj:?}\n").as_bytes())
        }
        "file" => file_op(vm, host),
        "setsystemparam" => {
            let _value = pop(vm)?;
            let key = match pop(vm)? {
                Obj::Lit(n) | Obj::Name(n) => n,
                _ => String::new(),
            };
            let lower = key.to_ascii_lowercase();
            if lower.contains("sandbox") || lower.contains("mcp") || lower.contains("permit") {
                Err(Policy::enforce().reject_document_control("sandbox or MCP policy"))
            } else {
                host.warn(Warning::new("W-ps-systemparam", "system parameters are ignored"));
                Ok(())
            }
        }
        "quit" => Err(language("E-ps-quit", "quit")),
        _ => Err(language("E-ps-undefined", format!("undefined name {name}"))),
    }
}

fn arith(name: &str, vm: &mut Vm) -> Result<()> {
    let b = num(&pop(vm)?)?;
    let a = num(&pop(vm)?)?;
    if matches!(name, "div" | "idiv") && b == 0.0 {
        return Err(language("E-ps-undefinedresult", "division by zero"));
    }
    if name == "idiv" {
        return push(vm, Obj::Int((a as i64) / (b as i64)));
    }
    let v = match name {
        "add" => a + b,
        "sub" => a - b,
        "mul" => a * b,
        "div" => a / b,
        _ => 0.0,
    };
    if v.fract() == 0.0 && v.abs() < i64::MAX as f64 {
        push(vm, Obj::Int(v as i64))
    } else {
        push(vm, Obj::Real(v))
    }
}

fn file_op(vm: &mut Vm, host: &mut dyn Host) -> Result<()> {
    let mode = match pop(vm)? {
        Obj::Str(b) => b,
        _ => return Err(language("E-ps-typecheck", "file expects a mode string")),
    };
    let path = match pop(vm)? {
        Obj::Str(b) => String::from_utf8_lossy(&b).into_owned(),
        _ => return Err(language("E-ps-typecheck", "file expects a path string")),
    };
    if path.to_ascii_lowercase().contains("%pipe%") {
        return Err(security("E-sandbox-process", "pipes are denied"));
    }
    if mode.contains(&b'w') {
        host.write_file(&path, b"")?;
        push(vm, Obj::Null)
    } else {
        push(vm, Obj::Str(host.read_file(&path)?))
    }
}

fn expect_bool(obj: Obj) -> Result<bool> {
    match obj {
        Obj::Bool(v) => Ok(v),
        _ => Err(language("E-ps-typecheck", "expected a bool")),
    }
}

fn objs_eq(a: &Obj, b: &Obj) -> bool {
    match (a, b) {
        (Obj::Int(x), Obj::Int(y)) => x == y,
        (Obj::Int(x), Obj::Real(y)) | (Obj::Real(y), Obj::Int(x)) => *x as f64 == *y,
        (Obj::Real(x), Obj::Real(y)) => x == y,
        (Obj::Bool(x), Obj::Bool(y)) => x == y,
        (Obj::Lit(x), Obj::Lit(y)) | (Obj::Name(x), Obj::Name(y)) => x == y,
        (Obj::Str(x), Obj::Str(y)) => x == y,
        _ => false,
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn next_obj(&mut self) -> Result<Option<Obj>> {
        self.skip();
        if self.i >= self.b.len() {
            return Ok(None);
        }
        let c = self.b[self.i];
        if c == b'{' {
            self.i += 1;
            let mut body = Vec::new();
            loop {
                self.skip();
                if self.i >= self.b.len() {
                    return Err(language("E-ps-syntax", "unclosed procedure"));
                }
                if self.b[self.i] == b'}' {
                    self.i += 1;
                    break;
                }
                body.push(self.next_obj()?.ok_or_else(|| language("E-ps-syntax", "unclosed procedure"))?);
            }
            return Ok(Some(Obj::Proc(body)));
        }
        if c == b'}' {
            return Err(language("E-ps-syntax", "unmatched }"));
        }
        if c == b'/' {
            self.i += 1;
            return Ok(Some(Obj::Lit(self.read_name())));
        }
        if c == b'(' {
            return Ok(Some(Obj::Str(self.read_string()?)));
        }
        if c == b'+' || c == b'-' || c == b'.' || c.is_ascii_digit() {
            if let Some(n) = self.read_number()? {
                return Ok(Some(n));
            }
        }
        let name = self.read_name();
        if name.is_empty() {
            return Err(language("E-ps-syntax", "empty token"));
        }
        Ok(Some(Obj::Name(name)))
    }

    fn skip(&mut self) {
        loop {
            while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
            if self.i < self.b.len() && self.b[self.i] == b'%' {
                while self.i < self.b.len() && self.b[self.i] != b'\n' {
                    self.i += 1;
                }
                continue;
            }
            break;
        }
    }

    fn read_name(&mut self) -> String {
        let start = self.i;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_whitespace()
                || matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
            {
                break;
            }
            self.i += 1;
        }
        String::from_utf8_lossy(&self.b[start..self.i]).into_owned()
    }

    fn read_number(&mut self) -> Result<Option<Obj>> {
        let start = self.i;
        if self.b[self.i] == b'+' || self.b[self.i] == b'-' {
            self.i += 1;
        }
        let mut saw_digit = false;
        let mut saw_dot = false;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_digit() {
                saw_digit = true;
                self.i += 1;
            } else if c == b'.' && !saw_dot {
                saw_dot = true;
                self.i += 1;
            } else {
                break;
            }
        }
        if !saw_digit {
            self.i = start;
            return Ok(None);
        }
        let text = std::str::from_utf8(&self.b[start..self.i]).unwrap_or("");
        if saw_dot {
            Ok(Some(Obj::Real(text.parse().map_err(|_| language("E-ps-syntax", "bad real"))?)))
        } else {
            Ok(Some(Obj::Int(text.parse().map_err(|_| language("E-ps-syntax", "bad integer"))?)))
        }
    }

    fn read_string(&mut self) -> Result<Vec<u8>> {
        self.i += 1;
        let mut out = Vec::new();
        let mut depth = 1i32;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            if c == b'\\' {
                let n = self.b.get(self.i).copied().unwrap_or(b'\\');
                self.i += 1;
                out.push(match n {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    other => other,
                });
                continue;
            }
            if c == b'(' {
                depth += 1;
            }
            if c == b')' {
                depth -= 1;
                if depth == 0 {
                    return Ok(out);
                }
            }
            out.push(c);
        }
        Err(language("E-ps-syntax", "unclosed string"))
    }
}

impl std::fmt::Debug for Obj {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Obj::Null => write!(f, "null"),
            Obj::Bool(v) => write!(f, "{v}"),
            Obj::Int(v) => write!(f, "{v}"),
            Obj::Real(v) => write!(f, "{v}"),
            Obj::Name(v) | Obj::Lit(v) => write!(f, "/{v}"),
            Obj::Str(v) => write!(f, "{}", String::from_utf8_lossy(v)),
            Obj::Proc(_) => write!(f, "{{proc}}"),
            Obj::Font(n, s) => write!(f, "font {n} {s}"),
        }
    }
}
