//! Fogu → C++ for **Mbed OS 6**: the second backend of the tool.
//!
//! `fogu mcu mbed app.fg` writes an Mbed OS project — `main.cpp` (generated
//! here), `fogu_mbed.h` (the runtime, `runtime/fogu_mbed.h`), `mbed_app.json`,
//! `mbed-os.lib` and `CMakeLists.txt` — to be built with Mbed's own tools
//! (`mbed-tools compile`, Mbed Studio, Keil Studio Cloud) for an Mbed Enabled
//! board. The tool does not compile it: Mbed OS needs the Arm GNU toolchain.
//!
//! The backend covers the core of the language and of the `mcu` API (below);
//! what it does not cover is an error with its line, never silently dropped.
//! The rules are the ones of the Rust backend (`compiler.rs`): ints are 32-bit
//! and checked, handlers run from `mcu.delay` / `mcu.poll` / the top of a
//! loop, never inside an interrupt.
//!
//! - values: `int`, `bool`, `duration`, `str`, `char`, pins; the sized ints
//! - `let` / `const`, assignment (also `+=` … `>>=`), `if` / `else`, `while`,
//!   `loop`, `for i in a..b`, `break`, `continue`, functions, `return`
//! - arithmetic, comparisons, `&& || !`, the bit operators, templates, `print`
//! - `mcu.led()`, `mcu.button()`, `mcu.pin("PA5")` and `output input
//!   inputPullUp inputPullDown high low toggle write read`
//! - `mcu.delay`, `mcu.delayMs`, `mcu.millis`, `mcu.poll`, `mcu.every`
//! - `pin.onChange`, `pin.onClick`, `pin.onDblClick`, `pin.onPress`,
//!   `pin.onRelease`, `pin.onEdge`

use crate::chips::Board;
use crate::compiler::{sized_name, sized_range, CHAR_CHECK};
use fogu_core::runtime::ast::{BinaryOp, Block, Expr, ImportKind, LogicalOp, Stmt, TypeExpr, UnaryOp};
use fogu_core::runtime::{Lexer, Parser};
use std::collections::HashMap;
use std::path::Path;

/// The runtime written next to `main.cpp`.
const RUNTIME_H: &str = include_str!("../runtime/fogu_mbed.h");

/// The Mbed OS release the project asks for (the last one: Mbed OS 6.17).
const MBED_OS: &str = "https://github.com/ARMmbed/mbed-os/#mbed-os-6.17.0";

/// At most this many event handlers (bits of the pending word) and watched pins.
const MAX_HANDLERS: usize = 32;
const MAX_GESTURES: usize = 8;

/// A generated project.
pub struct Project {
    pub main_cpp: String,
    /// The Mbed target of the board (`NUCLEO_F401RE`).
    pub target: &'static str,
    pub handlers: usize,
    pub gestures: usize,
}

/// The Mbed OS target of a board, for the boards of the `mbed` platform.
pub fn target_of(board: &Board) -> Option<&'static str> {
    Some(match board.name {
        "nucleo-f401re" => "NUCLEO_F401RE",
        "nucleo-f411re" => "NUCLEO_F411RE",
        "nucleo-f446re" => "NUCLEO_F446RE",
        "nucleo-f103rb" => "NUCLEO_F103RB",
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum T {
    Int,
    Bool,
    Dur,
    Str,
    Pin,
    Unit,
}

impl T {
    fn name(self) -> &'static str {
        match self {
            T::Int => "int",
            T::Bool => "bool",
            T::Dur => "duration",
            T::Str => "str",
            T::Pin => "pin",
            T::Unit => "nothing",
        }
    }
    fn cpp(self) -> &'static str {
        match self {
            T::Int | T::Dur => "int32_t",
            T::Bool => "bool",
            T::Str => "fg::Str",
            T::Pin => "fg::Pin",
            T::Unit => "void",
        }
    }
}

#[derive(Clone)]
struct Var {
    ty: T,
    mutable: bool,
    cpp: String,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Pending,
    Compiling,
    Done,
}

struct Func {
    name: String,
    params: Vec<(String, T, Option<(i32, i32)>)>,
    ret: Option<T>,
    ret_declared: bool,
    ret_check: Option<(i32, i32)>,
    body: Block,
    line: u32,
    state: State,
    code: Vec<String>,
}

/// Where code is being written: the top level (`main`) or a function.
struct Cx {
    out: Vec<String>,
    depth: usize,
    scopes: Vec<HashMap<String, Var>>,
    func: Option<usize>,
    line: u32,
    loops: usize,
}

impl Cx {
    fn new(func: Option<usize>) -> Cx {
        Cx { out: vec![], depth: 1, scopes: vec![HashMap::new()], func, line: 0, loops: 0 }
    }
    fn emit(&mut self, s: impl AsRef<str>) {
        self.out.push(format!("{}{}", "    ".repeat(self.depth), s.as_ref()));
    }
}

struct Compiler<'a> {
    file: String,
    board: &'a Board,
    /// `import mcu from "mcu"`: the names the module is known by.
    module: Vec<String>,
    /// `import { delay } from "mcu"`: local name → member.
    members: HashMap<String, String>,
    globals: HashMap<String, Var>,
    global_order: Vec<(String, T)>,
    funcs: Vec<Func>,
    fn_index: HashMap<String, usize>,
    /// The call each handler slot makes.
    handlers: Vec<String>,
    gestures: usize,
    anon: usize,
    temps: usize,
}

/// A C string literal for `s`.
fn c_str(s: &str) -> String {
    let mut o = String::from("\"");
    for &b in s.as_bytes() {
        match b {
            b'"' => o.push_str("\\\""),
            b'\\' => o.push_str("\\\\"),
            b'\n' => o.push_str("\\n"),
            b'\r' => o.push_str("\\r"),
            b'\t' => o.push_str("\\t"),
            // octal, always three digits: a hex escape would swallow a following digit
            0x20..=0x7E => o.push(b as char),
            _ => o.push_str(&format!("\\{:03o}", b)),
        }
    }
    o.push('"');
    o
}

fn ident_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn l16(line: u32) -> u32 {
    line.min(u16::MAX as u32)
}

fn op_text(op: BinaryOp) -> &'static str {
    use BinaryOp::*;
    match op {
        Add => "+",
        Sub => "-",
        Mul => "*",
        Div => "/",
        Rem => "%",
        Pow => "**",
        Eq => "==",
        Ne => "!=",
        Lt => "<",
        Le => "<=",
        Gt => ">",
        Ge => ">=",
        BitAnd => "&",
        BitOr => "|",
        BitXor => "^",
        Shl => "<<",
        Shr => ">>",
    }
}

/// Parses and compiles `source` for `board` (a board of the mbed platform).
pub fn compile(source: &str, file: &str, board: &Board) -> Result<Project, String> {
    let Some(target) = target_of(board) else {
        return Err(format!(
            "'{}' is not a board of the mbed platform (see: fogu mcu boards --platform mbed)",
            board.name
        ));
    };
    let tokens = Lexer::new(source).tokenize().map_err(|e| format!("{}: {}", file, e))?;
    let program = Parser::new(tokens).parse_program().map_err(|e| format!("{}: {}", file, e))?;
    let mut c = Compiler {
        file: file.to_string(),
        board,
        module: vec![],
        members: HashMap::new(),
        globals: HashMap::new(),
        global_order: vec![],
        funcs: vec![],
        fn_index: HashMap::new(),
        handlers: vec![],
        gestures: 0,
        anon: 0,
        temps: 0,
    };
    // functions may be called before their declaration
    let mut line = 0;
    for s in &program {
        match s {
            Stmt::Line(n) => line = *n,
            Stmt::FnDecl { name, params, body } => c.declare_fn(line, name, params, body)?,
            _ => {}
        }
    }
    let mut cx = Cx::new(None);
    for s in &program {
        match s {
            Stmt::FnDecl { .. } => {}
            s => c.stmt(&mut cx, s)?,
        }
    }
    // functions nobody called are still checked
    for i in 0..c.funcs.len() {
        c.compile_fn(i)?;
    }
    Ok(Project { main_cpp: c.render(cx.out), target, handlers: c.handlers.len(), gestures: c.gestures })
}

impl<'a> Compiler<'a> {
    fn err(&self, line: u32, msg: impl AsRef<str>) -> String {
        if line > 0 {
            format!("{}:{}: {}", self.file, line, msg.as_ref())
        } else {
            format!("{}: {}", self.file, msg.as_ref())
        }
    }

    fn unsupported(&self, line: u32, what: &str) -> String {
        self.err(line, format!("{} is not available on the mbed backend (the default backend, `fogu mcu build`, has it)", what))
    }

    fn render(&self, main: Vec<String>) -> String {
        let mut o = String::new();
        o.push_str(&format!("// Generated by fogu-mcu from {} for Mbed OS 6 ({}). Do not edit: edit the .fg file.\n", self.file, target_of(self.board).unwrap_or("")));
        o.push_str(&format!("#define FG_HANDLERS {}\n", self.handlers.len().max(1)));
        o.push_str(&format!("#define FG_GESTURES {}\n", self.gestures.max(1)));
        o.push_str("#include \"mbed.h\"\n#include \"fogu_mbed.h\"\n\n");
        o.push_str(&format!("const char FG_SOURCE[] = {};\n\n", c_str(&self.file)));
        for (name, ty) in &self.global_order {
            o.push_str(&format!("static {} g_{};\n", ty.cpp(), name));
        }
        if !self.global_order.is_empty() {
            o.push('\n');
        }
        for f in &self.funcs {
            o.push_str(&format!("{};\n", self.signature(f)));
        }
        if !self.funcs.is_empty() {
            o.push('\n');
        }
        for f in &self.funcs {
            o.push_str(&format!("{} {{\n", self.signature(f)));
            for l in &f.code {
                o.push_str(l);
                o.push('\n');
            }
            if f.ret.unwrap_or(T::Unit) != T::Unit {
                o.push_str(&format!("    fg::fail(fg::E_NO_RETURN, {});\n", l16(f.line)));
            }
            o.push_str("}\n\n");
        }
        o.push_str("void fg_dispatch(uint32_t bits) {\n    (void)bits;\n");
        for (i, call) in self.handlers.iter().enumerate() {
            o.push_str(&format!("    if (bits & (1u << {})) {{ {} }}\n", i, call));
        }
        o.push_str("}\n\nint main() {\n    fg::init();\n");
        for l in main {
            o.push_str(&l);
            o.push('\n');
        }
        o.push_str("    fg::idle();\n}\n");
        o
    }

    fn signature(&self, f: &Func) -> String {
        let ps: Vec<String> = f.params.iter().map(|(n, t, _)| format!("{} v_{}", t.cpp(), n)).collect();
        format!("static {} f_{}({})", f.ret.unwrap_or(T::Unit).cpp(), f.name, ps.join(", "))
    }

    // ---- types ----------------------------------------------------------------

    fn type_of(&self, line: u32, t: &TypeExpr) -> Result<T, String> {
        match t {
            TypeExpr::Named(n) => match n.as_str() {
                "int" => Ok(T::Int),
                "bool" => Ok(T::Bool),
                "duration" => Ok(T::Dur),
                "str" | "char" => Ok(T::Str),
                "pin" => Ok(T::Pin),
                n => match sized_range(n) {
                    Some(Ok(_)) => Ok(T::Int),
                    Some(Err(why)) => Err(self.err(line, format!("type '{}' {}", n, why))),
                    None => Err(self.unsupported(line, &format!("the type '{}'", n))),
                },
            },
            other => Err(self.err(line, format!("unsupported type annotation '{}'", other))),
        }
    }

    /// What a sized annotation asks of the value bound to it.
    fn check_of(&self, t: &TypeExpr) -> Option<(i32, i32)> {
        match t {
            TypeExpr::Named(n) if n == "char" => Some(CHAR_CHECK),
            TypeExpr::Named(n) => sized_range(n)?.ok().flatten(),
            _ => None,
        }
    }

    fn checked(&self, code: String, check: Option<(i32, i32)>, line: u32) -> String {
        match check {
            Some(r) if r == CHAR_CHECK => format!("fg::one_char({}, {})", code, l16(line)),
            Some((lo, hi)) => format!("fg::range({}, {}, {}, {})", code, lo, hi, l16(line)),
            None => code,
        }
    }

    // ---- functions ------------------------------------------------------------

    fn declare_fn(&mut self, line: u32, name: &str, params: &[String], body: &Block) -> Result<(), String> {
        if !ident_ok(name) {
            return Err(self.err(line, format!("unsupported function name '{}'", name)));
        }
        if self.fn_index.contains_key(name) {
            return Err(self.err(line, format!("function '{}' is declared twice", name)));
        }
        let mut ps: Vec<(String, T, Option<(i32, i32)>)> = Vec::new();
        for p in params {
            if p.starts_with(fogu_core::runtime::ast::REST_PREFIX) {
                return Err(self.err(line, "variadic parameters (...args) are not supported"));
            }
            if !ident_ok(p) {
                return Err(self.err(line, format!("unsupported parameter name '{}'", p)));
            }
            ps.push((p.clone(), T::Int, None)); // unannotated parameters are ints
        }
        let mut ret = None;
        let mut ret_check = None;
        let mut l = line;
        for s in body.iter() {
            match s {
                Stmt::Line(n) => l = *n,
                Stmt::ReturnType(t) => {
                    ret = Some(if matches!(t, TypeExpr::Named(n) if n == "nil") { T::Unit } else { self.type_of(l, t)? });
                    ret_check = self.check_of(t);
                }
                Stmt::CheckType { name: pn, ty } => {
                    let t = self.type_of(l, ty)?;
                    if let Some(p) = ps.iter_mut().find(|(n, _, _)| n == pn) {
                        p.1 = t;
                        p.2 = self.check_of(ty);
                    }
                }
                Stmt::Expr(Expr::Assign { value, .. }) if matches!(&**value, Expr::Logical { op: LogicalOp::Coalesce, .. }) => {
                    return Err(self.err(l, "default parameter values are not supported"));
                }
                _ => break,
            }
        }
        self.fn_index.insert(name.to_string(), self.funcs.len());
        self.funcs.push(Func {
            name: name.to_string(),
            params: ps,
            ret_declared: ret.is_some(),
            ret,
            ret_check,
            body: body.clone(),
            line,
            state: State::Pending,
            code: vec![],
        });
        Ok(())
    }

    fn compile_fn(&mut self, i: usize) -> Result<(), String> {
        if self.funcs[i].state != State::Pending {
            return Ok(());
        }
        self.funcs[i].state = State::Compiling;
        let mut cx = Cx::new(Some(i));
        cx.line = self.funcs[i].line;
        for (n, t, _) in self.funcs[i].params.clone() {
            cx.scopes[0].insert(n.clone(), Var { ty: t, mutable: true, cpp: format!("v_{}", n) });
        }
        let body = self.funcs[i].body.clone();
        for s in body.iter() {
            match s {
                Stmt::ReturnType(_) | Stmt::CheckType { .. } => {}
                s => self.stmt(&mut cx, s)?,
            }
        }
        let f = &mut self.funcs[i];
        if f.ret.is_none() {
            f.ret = Some(T::Unit);
        }
        f.code = cx.out;
        f.state = State::Done;
        Ok(())
    }

    fn user_call(&mut self, cx: &mut Cx, fi: usize, args: &[Expr]) -> Result<(String, T), String> {
        let name = self.funcs[fi].name.clone();
        let params = self.funcs[fi].params.clone();
        if args.len() != params.len() {
            return Err(self.err(cx.line, format!("'{}' takes {} argument(s), got {}", name, params.len(), args.len())));
        }
        let mut codes = vec![];
        for (a, (pn, pt, check)) in args.iter().zip(&params) {
            let c = self.arg(cx, &format!("parameter '{}' of '{}'", pn, name), a, *pt)?;
            codes.push(self.checked(c, *check, cx.line));
        }
        self.compile_fn(fi)?;
        let Some(ret) = self.funcs[fi].ret else {
            return Err(self.err(
                cx.line,
                format!("recursive function '{}' needs a return type annotation, e.g. fn {}(n: int): int", name, name),
            ));
        };
        Ok((format!("f_{}({})", name, codes.join(", ")), ret))
    }

    /// The slot of an event handler: a function name or `() => { … }`.
    fn handler(&mut self, cx: &mut Cx, e: &Expr) -> Result<usize, String> {
        let line = cx.line;
        let fi = match e {
            Expr::Ident(n) if self.lookup(cx, &n.text).is_none() && self.fn_index.contains_key(&n.text) => self.fn_index[&n.text],
            Expr::Fn { params, body } => {
                if !params.is_empty() {
                    return Err(self.err(line, "an event handler takes no parameters"));
                }
                self.anon += 1;
                let name = format!("handler{}", self.anon);
                self.declare_fn(line, &name, &[], body)?;
                self.fn_index[&name]
            }
            _ => return Err(self.err(line, "an event handler is a function name or () => { … }")),
        };
        if !self.funcs[fi].params.is_empty() {
            return Err(self.err(line, format!("event handler '{}' must take no parameters", self.funcs[fi].name)));
        }
        if self.handlers.len() >= MAX_HANDLERS {
            return Err(self.err(line, format!("at most {} event handlers", MAX_HANDLERS)));
        }
        self.compile_fn(fi)?;
        self.handlers.push(format!("f_{}();", self.funcs[fi].name));
        Ok(self.handlers.len() - 1)
    }

    // ---- names ----------------------------------------------------------------

    fn lookup(&self, cx: &Cx, name: &str) -> Option<Var> {
        for s in cx.scopes.iter().rev() {
            if let Some(v) = s.get(name) {
                return Some(v.clone());
            }
        }
        self.globals.get(name).cloned()
    }

    fn declare(&mut self, cx: &mut Cx, name: &str, ty: T, mutable: bool) -> Result<String, String> {
        if !ident_ok(name) {
            return Err(self.err(cx.line, format!("unsupported variable name '{}'", name)));
        }
        // the top level of the program: a global (functions see it)
        if cx.func.is_none() && cx.scopes.len() == 1 {
            if self.globals.contains_key(name) {
                return Err(self.err(cx.line, format!("'{}' is already declared", name)));
            }
            let cpp = format!("g_{}", name);
            self.globals.insert(name.to_string(), Var { ty, mutable, cpp: cpp.clone() });
            self.global_order.push((name.to_string(), ty));
            return Ok(cpp);
        }
        let scope = cx.scopes.last_mut().unwrap();
        if scope.contains_key(name) {
            return Err(self.err(cx.line, format!("'{}' is already declared in this block", name)));
        }
        // a local of an inner block may shadow an outer one: number it
        self.temps += 1;
        let cpp = format!("v_{}_{}", name, self.temps);
        scope.insert(name.to_string(), Var { ty, mutable, cpp: cpp.clone() });
        Ok(cpp)
    }

    // ---- statements -----------------------------------------------------------

    fn block(&mut self, cx: &mut Cx, body: &Stmt) -> Result<(), String> {
        cx.scopes.push(HashMap::new());
        cx.depth += 1;
        let r = match body {
            Stmt::Block(stmts) => stmts.iter().try_for_each(|s| self.stmt(cx, s)),
            s => self.stmt(cx, s),
        };
        cx.depth -= 1;
        cx.scopes.pop();
        r
    }

    fn stmt(&mut self, cx: &mut Cx, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Line(n) => cx.line = *n,
            Stmt::Import { kind, path } => {
                if cx.func.is_some() || cx.scopes.len() > 1 {
                    return Err(self.err(cx.line, "imports must be at the top level"));
                }
                if path != "mcu" {
                    return Err(self.err(cx.line, format!("only `import … from \"mcu\"` is available in firmware, not \"{}\"", path)));
                }
                match kind {
                    ImportKind::Named { alias } | ImportKind::Namespace { alias } => self.module.push(alias.clone()),
                    ImportKind::Members { members } => {
                        for (member, local) in members {
                            self.members.insert(local.clone(), member.clone());
                        }
                    }
                    ImportKind::Combined { .. } => return Err(self.err(cx.line, "use `import mcu from \"mcu\"` or `import { … } from \"mcu\"`")),
                }
            }
            Stmt::Let { name, mutable, init, ty, .. } => {
                let (mut code, t) = self.expr(cx, init)?;
                if t == T::Unit {
                    return Err(self.err(cx.line, "this call returns no value"));
                }
                if let Some(ann) = ty {
                    let want = self.type_of(cx.line, ann)?;
                    if want != t {
                        return Err(self.err(cx.line, format!("'{}' is declared {} but the value is {}", name, want.name(), t.name())));
                    }
                    code = self.checked(code, self.check_of(ann), cx.line);
                }
                let cpp = self.declare(cx, name, t, *mutable)?;
                if cpp.starts_with("g_") {
                    cx.emit(format!("{} = {};", cpp, code));
                } else {
                    cx.emit(format!("{} {} = {};", t.cpp(), cpp, code));
                }
            }
            Stmt::Expr(Expr::Assign { target, op, value }) => {
                let Expr::Ident(name) = &**target else {
                    return Err(self.err(cx.line, "only a variable can be assigned"));
                };
                let Some(var) = self.lookup(cx, &name.text) else {
                    return Err(self.err(cx.line, format!("unknown variable '{}'", name.text)));
                };
                if !var.mutable {
                    return Err(self.err(cx.line, format!("'{}' is a const and cannot be assigned", name.text)));
                }
                let (mut code, mut t) = self.expr(cx, value)?;
                if let Some(op) = op {
                    let (c2, t2) = self.binary(cx.line, *op, (var.cpp.clone(), var.ty), (code, t))?;
                    code = c2;
                    t = t2;
                }
                if t != var.ty {
                    return Err(self.err(cx.line, format!("'{}' is {} but the value is {}", name.text, var.ty.name(), t.name())));
                }
                cx.emit(format!("{} = {};", var.cpp, code));
            }
            Stmt::Expr(e) => {
                let (code, _) = self.expr(cx, e)?;
                cx.emit(format!("{};", code));
            }
            Stmt::Block(_) => {
                cx.emit("{");
                self.block(cx, s)?;
                cx.emit("}");
            }
            Stmt::If { cond, then_branch, else_branch } => {
                let c = self.condition(cx, "if", cond)?;
                cx.emit(format!("if ({}) {{", c));
                self.block(cx, then_branch)?;
                match else_branch {
                    Some(e) => {
                        cx.emit("} else {");
                        self.block(cx, e)?;
                        cx.emit("}");
                    }
                    None => cx.emit("}"),
                }
            }
            Stmt::While { cond, body, .. } => {
                let c = self.condition(cx, "while", cond)?;
                cx.emit(format!("while ({}) {{", c));
                // every turn of a loop runs the event handlers
                cx.depth += 1;
                cx.emit("fg::poll();");
                cx.depth -= 1;
                cx.loops += 1;
                let r = self.block(cx, body);
                cx.loops -= 1;
                r?;
                cx.emit("}");
            }
            Stmt::For { var, var2, iter, body, .. } => {
                if var2.is_some() {
                    return Err(self.err(cx.line, "`for a, b in …` is not supported"));
                }
                let Expr::Range { start, end } = iter else {
                    return Err(self.unsupported(cx.line, "a `for` over anything but a range (`for i in a..b`)"));
                };
                let a = self.arg(cx, "the start of the range", start, T::Int)?;
                let b = self.arg(cx, "the end of the range", end, T::Int)?;
                self.temps += 1;
                let (i, hi) = (format!("v_{}_{}", var, self.temps), format!("fg_end_{}", self.temps));
                cx.emit(format!("for (int32_t {} = {}, {} = {}; {} < {}; {}++) {{", i, a, hi, b, i, hi, i));
                cx.depth += 1;
                cx.emit("fg::poll();");
                cx.depth -= 1;
                cx.scopes.push(HashMap::from([(var.clone(), Var { ty: T::Int, mutable: false, cpp: i })]));
                cx.loops += 1;
                let r = self.block(cx, body);
                cx.loops -= 1;
                cx.scopes.pop();
                r?;
                cx.emit("}");
            }
            Stmt::Break | Stmt::Continue => {
                if cx.loops == 0 {
                    return Err(self.err(cx.line, "'break' / 'continue' outside a loop"));
                }
                cx.emit(if matches!(s, Stmt::Break) { "break;" } else { "continue;" });
            }
            Stmt::Return(value) => {
                let Some(fi) = cx.func else {
                    return Err(self.err(cx.line, "'return' at the top level is not supported"));
                };
                let (code, t) = match value {
                    Some(v) => self.expr(cx, v)?,
                    None => (String::new(), T::Unit),
                };
                match self.funcs[fi].ret {
                    None => self.funcs[fi].ret = Some(t),
                    Some(r) if r != t => {
                        let how = if self.funcs[fi].ret_declared { "is declared to return" } else { "already returns" };
                        return Err(self.err(cx.line, format!("function '{}' {} {}, but this returns {}", self.funcs[fi].name, how, r.name(), t.name())));
                    }
                    _ => {}
                }
                if t == T::Unit {
                    cx.emit("return;");
                } else {
                    let code = self.checked(code, self.funcs[fi].ret_check, cx.line);
                    cx.emit(format!("return {};", code));
                }
            }
            Stmt::FnDecl { name, .. } => {
                return Err(self.err(cx.line, format!("function '{}': nested functions are not supported (declare it at the top level)", name)));
            }
            Stmt::CheckType { .. } | Stmt::ReturnType(_) => {}
            Stmt::LetList { .. } => return Err(self.err(cx.line, "destructuring (const [a, b] = ...) is not supported")),
            Stmt::Defer(_) | Stmt::Deferring(_) => return Err(self.err(cx.line, "'defer' is not supported on a microcontroller (call the clean-up before each return)")),
            Stmt::Struct(_) | Stmt::Interface(_) => return Err(self.err(cx.line, "structs and interfaces are not supported")),
            Stmt::Export(_) => return Err(self.err(cx.line, "export is not supported (the program is a single file)")),
            Stmt::Select { .. } | Stmt::SendStmt { .. } => return Err(self.err(cx.line, "channels are not supported")),
            Stmt::MatchStmt { .. } => return Err(self.err(cx.line, "match is not supported (use if / else)")),
        }
        Ok(())
    }

    fn condition(&mut self, cx: &mut Cx, what: &str, e: &Expr) -> Result<String, String> {
        let (c, t) = self.expr(cx, e)?;
        if t != T::Bool {
            return Err(self.err(cx.line, format!("the condition of '{}' must be a bool, not {} (write e.g. 'x != 0')", what, t.name())));
        }
        Ok(c)
    }

    fn arg(&mut self, cx: &mut Cx, what: &str, e: &Expr, want: T) -> Result<String, String> {
        let (c, t) = self.expr(cx, e)?;
        if t != want {
            let hint = if want == T::Dur && t == T::Int { " (write e.g. 500ms, or use mcu.delayMs(n))" } else { "" };
            return Err(self.err(cx.line, format!("{} needs {}, got {}{}", what, want.name(), t.name(), hint)));
        }
        Ok(c)
    }

    // ---- expressions ----------------------------------------------------------

    fn expr(&mut self, cx: &mut Cx, e: &Expr) -> Result<(String, T), String> {
        match e {
            Expr::Int(n) => {
                if *n > i32::MAX as i64 {
                    return Err(self.err(cx.line, format!("{} does not fit in a 32-bit int", n)));
                }
                Ok((format!("INT32_C({})", n), T::Int))
            }
            Expr::Bool(b) => Ok((b.to_string(), T::Bool)),
            Expr::Duration(ns) => {
                let ms = ns / 1_000_000;
                if ms > i32::MAX as i64 {
                    return Err(self.err(cx.line, "the duration does not fit (about 24 days at most)"));
                }
                Ok((format!("INT32_C({})", ms), T::Dur))
            }
            Expr::Str(s) => Ok((format!("fg::Str({}, {})", c_str(s), l16(cx.line)), T::Str)),
            Expr::Template(parts) => {
                // the parts, concatenated as text
                let mut code = String::new();
                for p in parts {
                    let piece = match p {
                        Expr::Str(s) => format!("fg::Str({}, {})", c_str(s), l16(cx.line)),
                        other => {
                            let (c, t) = self.expr(cx, other)?;
                            match t {
                                T::Str => c,
                                T::Int => format!("fg::Str::of_int({}, {})", c, l16(cx.line)),
                                T::Bool => format!("fg::Str(({}) ? \"true\" : \"false\", {})", c, l16(cx.line)),
                                t => return Err(self.err(cx.line, format!("a {} cannot be put in a text here (print it instead)", t.name()))),
                            }
                        }
                    };
                    code = if code.is_empty() { piece } else { format!("fg::Str::concat({}, {}, {})", code, piece, l16(cx.line)) };
                }
                if code.is_empty() {
                    code = "fg::Str()".into();
                }
                Ok((code, T::Str))
            }
            Expr::Ident(name) => match self.lookup(cx, &name.text) {
                Some(v) => Ok((v.cpp, v.ty)),
                None if name.text == "mcu" && self.module.is_empty() => Err(self.err(cx.line, "unknown name 'mcu' (add: import mcu from \"mcu\")")),
                None => Err(self.err(cx.line, format!("unknown name '{}'", name.text))),
            },
            Expr::Unary { op, right } => {
                if let (UnaryOp::Neg, Expr::Int(n)) = (op, &**right) {
                    if *n > i32::MAX as i64 + 1 {
                        return Err(self.err(cx.line, format!("-{} does not fit in a 32-bit int", n)));
                    }
                    // INT32_MIN cannot be written as a negated literal
                    return Ok((if *n == i32::MAX as i64 + 1 { "INT32_MIN".into() } else { format!("(-INT32_C({}))", n) }, T::Int));
                }
                let (c, t) = self.expr(cx, right)?;
                match (op, t) {
                    (UnaryOp::Neg, T::Int | T::Dur) => Ok((format!("fg::neg({}, {})", c, l16(cx.line)), t)),
                    (UnaryOp::Not, T::Bool) => Ok((format!("(!{})", c), T::Bool)),
                    (UnaryOp::BitNot, T::Int) => Ok((format!("(~{})", c), T::Int)),
                    (UnaryOp::Neg, t) => Err(self.err(cx.line, format!("cannot negate {}", t.name()))),
                    (UnaryOp::Not, t) => Err(self.err(cx.line, format!("'!' needs a bool, not {}", t.name()))),
                    (UnaryOp::BitNot, t) => Err(self.err(cx.line, format!("'~' needs an int, not {}", t.name()))),
                }
            }
            Expr::Binary { left, op, right } => {
                let l = self.expr(cx, left)?;
                let r = self.expr(cx, right)?;
                self.binary(cx.line, *op, l, r)
            }
            Expr::Logical { left, op, right } => {
                let sym = match op {
                    LogicalOp::And => "&&",
                    LogicalOp::Or => "||",
                    LogicalOp::Coalesce => return Err(self.err(cx.line, "'??' is not supported (there is no nil)")),
                };
                let (l, lt) = self.expr(cx, left)?;
                let (r, rt) = self.expr(cx, right)?;
                if lt != T::Bool || rt != T::Bool {
                    return Err(self.err(cx.line, format!("'{}' needs bools, got {} and {}", sym, lt.name(), rt.name())));
                }
                Ok((format!("({} {} {})", l, sym, r), T::Bool))
            }
            Expr::Call { callee, args } => self.call(cx, callee, args),
            Expr::Assign { .. } => Err(self.err(cx.line, "an assignment is a statement, not a value")),
            Expr::Float(_) => Err(self.err(cx.line, "floats are not supported (ints are 32-bit; use ints, e.g. millivolts instead of volts)")),
            Expr::Nil => Err(self.err(cx.line, "nil is not supported")),
            Expr::List(_) => Err(self.unsupported(cx.line, "a list / bytes value")),
            Expr::Access { field, .. } => Err(self.err(cx.line, format!("'.{}' is not a value here (call it: .{}(…))", field, field))),
            _ => Err(self.unsupported(cx.line, "this expression")),
        }
    }

    fn binary(&self, line: u32, op: BinaryOp, (a, ta): (String, T), (b, tb): (String, T)) -> Result<(String, T), String> {
        use BinaryOp::*;
        let result = match (op, ta, tb) {
            (Add | Sub | Mul | Div | Rem | Pow, T::Int, T::Int) => Some(T::Int),
            (BitAnd | BitOr | BitXor | Shl | Shr, T::Int, T::Int) => Some(T::Int),
            (Add | Sub, T::Dur, T::Dur) => Some(T::Dur),
            (Mul, T::Dur, T::Int) | (Mul, T::Int, T::Dur) | (Div, T::Dur, T::Int) => Some(T::Dur),
            (Div, T::Dur, T::Dur) => Some(T::Int),
            (Add, T::Str, T::Str) => return Ok((format!("fg::Str::concat({}, {}, {})", a, b, l16(line)), T::Str)),
            (Eq, T::Str, T::Str) => return Ok((format!("{}.eq({})", a, b), T::Bool)),
            (Ne, T::Str, T::Str) => return Ok((format!("(!{}.eq({}))", a, b), T::Bool)),
            (Eq | Ne, x, y) if x == y && matches!(x, T::Int | T::Bool | T::Dur) => Some(T::Bool),
            (Lt | Le | Gt | Ge, T::Int, T::Int) | (Lt | Le | Gt | Ge, T::Dur, T::Dur) => Some(T::Bool),
            _ => None,
        };
        let checked = match op {
            Add => Some("add"),
            Sub => Some("sub"),
            Mul => Some("mul"),
            Div => Some("div"),
            Rem => Some("rem"),
            Pow => Some("pow"),
            Shl => Some("shl"),
            Shr => Some("shr"),
            _ => None,
        };
        match (result, checked) {
            (Some(t), Some(f)) => Ok((format!("fg::{}({}, {}, {})", f, a, b, l16(line)), t)),
            (Some(t), None) => Ok((format!("({} {} {})", a, op_text(op), b), t)),
            (None, _) => Err(self.err(line, format!("cannot apply '{}' to {} and {}", op_text(op), ta.name(), tb.name()))),
        }
    }

    fn args_n(&self, line: u32, what: &str, args: &[Expr], n: usize) -> Result<(), String> {
        if args.len() != n {
            return Err(self.err(line, format!("{} takes {} argument(s), got {}", what, n, args.len())));
        }
        Ok(())
    }

    fn call(&mut self, cx: &mut Cx, callee: &Expr, args: &[Expr]) -> Result<(String, T), String> {
        match callee {
            Expr::Ident(name) if self.lookup(cx, &name.text).is_none() => {
                if let Some(&fi) = self.fn_index.get(&name.text) {
                    return self.user_call(cx, fi, args);
                }
                if let Some(m) = self.members.get(&name.text).cloned() {
                    return self.mcu_call(cx, &m, args);
                }
                match name.text.as_str() {
                    "print" => self.print(cx, args),
                    "len" => {
                        self.args_n(cx.line, "len", args, 1)?;
                        let s = self.arg(cx, "len", &args[0], T::Str)?;
                        Ok((format!("{}.len()", s), T::Int))
                    }
                    "int" => {
                        self.args_n(cx.line, "int", args, 1)?;
                        let (c, t) = self.expr(cx, &args[0])?;
                        match t {
                            T::Str => Ok((format!("{}.to_int({})", c, l16(cx.line)), T::Int)),
                            T::Int | T::Dur => Ok((c, T::Int)),
                            T::Bool => Ok((format!("(({}) ? 1 : 0)", c), T::Int)),
                            t => Err(self.err(cx.line, format!("int() takes a str, int, bool or duration, not {}", t.name()))),
                        }
                    }
                    "str" => {
                        self.args_n(cx.line, "str", args, 1)?;
                        let (c, t) = self.expr(cx, &args[0])?;
                        match t {
                            T::Str => Ok((c, T::Str)),
                            T::Int => Ok((format!("fg::Str::of_int({}, {})", c, l16(cx.line)), T::Str)),
                            T::Bool => Ok((format!("fg::Str(({}) ? \"true\" : \"false\", {})", c, l16(cx.line)), T::Str)),
                            t => Err(self.err(cx.line, format!("str() takes an int, a bool or a str, not {}", t.name()))),
                        }
                    }
                    "char" => {
                        self.args_n(cx.line, "char", args, 1)?;
                        let (c, t) = self.expr(cx, &args[0])?;
                        match t {
                            T::Int => Ok((format!("fg::Str::of_code({}, {})", c, l16(cx.line)), T::Str)),
                            T::Str => Ok((format!("fg::one_char({}, {})", c, l16(cx.line)), T::Str)),
                            t => Err(self.err(cx.line, format!("char() takes an int (the character's code) or a str of one character, not {}", t.name()))),
                        }
                    }
                    n if sized_range(n).is_some() => {
                        self.args_n(cx.line, n, args, 1)?;
                        if let Some(Err(why)) = sized_range(n) {
                            return Err(self.err(cx.line, format!("{}() {}", n, why)));
                        }
                        let (c, t) = self.expr(cx, &args[0])?;
                        let c = match t {
                            T::Int | T::Dur => c,
                            T::Bool => format!("(({}) ? 1 : 0)", c),
                            t => return Err(self.err(cx.line, format!("{}() takes an int or a bool, not {}", n, t.name()))),
                        };
                        Ok((
                            match sized_name(n) {
                                "int8" => format!("((int32_t)(int8_t)(uint8_t)({}))", c),
                                "int16" => format!("((int32_t)(int16_t)(uint16_t)({}))", c),
                                "uint8" | "byte" => format!("((int32_t)(uint8_t)({}))", c),
                                "uint16" => format!("((int32_t)(uint16_t)({}))", c),
                                "uint32" | "uint" | "uintptr" => format!("fg::range({}, 0, INT32_MAX, {})", c, l16(cx.line)),
                                _ => c,
                            },
                            T::Int,
                        ))
                    }
                    other => Err(self.err(cx.line, format!("unknown function '{}'", other))),
                }
            }
            Expr::Access { target, field } => {
                if let Expr::Ident(n) = &**target {
                    if self.lookup(cx, &n.text).is_none() && self.module.contains(&n.text) {
                        return self.mcu_call(cx, field, args);
                    }
                }
                let (obj, t) = self.expr(cx, target)?;
                match t {
                    T::Pin => self.pin_call(cx, obj, field, args),
                    T::Str => match field.as_str() {
                        "len" => {
                            self.args_n(cx.line, "str.len", args, 0)?;
                            Ok((format!("{}.len()", obj), T::Int))
                        }
                        "code" => {
                            self.args_n(cx.line, "str.code", args, 0)?;
                            Ok((format!("{}.code({})", obj, l16(cx.line)), T::Int))
                        }
                        other => Err(self.unsupported(cx.line, &format!("str.{}", other))),
                    },
                    t => Err(self.err(cx.line, format!("a {} has no method '{}'", t.name(), field))),
                }
            }
            _ => Err(self.err(cx.line, "this cannot be called")),
        }
    }

    fn print(&mut self, cx: &mut Cx, args: &[Expr]) -> Result<(String, T), String> {
        let mut parts: Vec<String> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                parts.push("fg::sep()".into());
            }
            // a template is printed piece by piece: no str is built
            let pieces: Vec<&Expr> = match a {
                Expr::Template(ps) => ps.iter().collect(),
                other => vec![other],
            };
            for p in pieces {
                if let Expr::Str(s) = p {
                    parts.push(format!("fg::print_lit({})", c_str(s)));
                    continue;
                }
                let (c, t) = self.expr(cx, p)?;
                parts.push(match t {
                    T::Int => format!("fg::print_int({})", c),
                    T::Bool => format!("fg::print_bool({})", c),
                    T::Dur => format!("fg::print_dur({})", c),
                    T::Str => format!("fg::print_str({})", c),
                    t => return Err(self.err(cx.line, format!("a {} cannot be printed", t.name()))),
                });
            }
        }
        parts.push("fg::newline()".into());
        Ok((format!("({})", parts.join(", ")), T::Unit))
    }

    /// "PA5" → `PA_5` (the Mbed name of an STM32 pin).
    fn pin_name(&self, line: u32, s: &str) -> Result<String, String> {
        let u = s.trim().to_ascii_uppercase();
        let b = u.as_bytes();
        let ok = b.len() >= 3 && b[0] == b'P' && matches!(b[1], b'A'..=b'E' | b'H') && u[2..].parse::<u8>().is_ok_and(|n| n <= 15);
        if !ok {
            return Err(self.err(line, format!("'{}' is not a pin name of this board (e.g. \"PA5\", \"PC13\")", s)));
        }
        Ok(format!("P{}_{}", b[1] as char, &u[2..]))
    }

    fn mcu_call(&mut self, cx: &mut Cx, member: &str, args: &[Expr]) -> Result<(String, T), String> {
        let line = cx.line;
        let what = format!("mcu.{}", member);
        match member {
            "led" => {
                self.args_n(line, &what, args, 0)?;
                Ok(("fg::Pin(LED1)".into(), T::Pin))
            }
            "button" => {
                self.args_n(line, &what, args, 0)?;
                Ok(("fg::Pin(BUTTON1)".into(), T::Pin))
            }
            "pin" => {
                self.args_n(line, &what, args, 1)?;
                let Expr::Str(s) = &args[0] else {
                    return Err(self.err(line, "mcu.pin takes the pin's name as a string literal, e.g. mcu.pin(\"PA5\")"));
                };
                Ok((format!("fg::Pin({})", self.pin_name(line, s)?), T::Pin))
            }
            "delay" => {
                self.args_n(line, &what, args, 1)?;
                let d = self.arg(cx, &what, &args[0], T::Dur)?;
                Ok((format!("fg::delay_ms({})", d), T::Unit))
            }
            "delayMs" => {
                self.args_n(line, &what, args, 1)?;
                let d = self.arg(cx, &what, &args[0], T::Int)?;
                Ok((format!("fg::delay_ms({})", d), T::Unit))
            }
            "millis" => {
                self.args_n(line, &what, args, 0)?;
                Ok(("fg::millis()".into(), T::Int))
            }
            "poll" => {
                self.args_n(line, &what, args, 0)?;
                Ok(("fg::poll()".into(), T::Unit))
            }
            "every" => {
                self.args_n(line, &what, args, 2)?;
                let d = self.arg(cx, &what, &args[0], T::Dur)?;
                let slot = self.handler(cx, &args[1])?;
                Ok((format!("fg::every({}, {})", d, slot), T::Unit))
            }
            other => Err(self.unsupported(line, &format!("mcu.{}", other))),
        }
    }

    /// The literal options of a handler registration.
    fn options<'e>(&self, line: u32, what: &str, e: Option<&'e Expr>, allowed: &[&str]) -> Result<HashMap<String, &'e Expr>, String> {
        let mut m = HashMap::new();
        let Some(e) = e else { return Ok(m) };
        let Expr::Map(items) = e else {
            return Err(self.err(line, format!("the options of {} are a map literal: {{ … }}", what)));
        };
        for (k, v) in items {
            if !allowed.contains(&k.as_str()) {
                return Err(self.err(line, format!("{} has no option '{}' ({})", what, k, allowed.join(", "))));
            }
            m.insert(k.to_string(), v);
        }
        Ok(m)
    }

    fn pin_call(&mut self, cx: &mut Cx, obj: String, method: &str, args: &[Expr]) -> Result<(String, T), String> {
        let line = cx.line;
        let what = format!("pin.{}", method);
        match method {
            "output" | "input" | "inputPullUp" | "inputPullDown" => {
                self.args_n(line, &what, args, 0)?;
                Ok((
                    match method {
                        "output" => format!("{}.output()", obj),
                        "input" => format!("{}.input(0)", obj),
                        "inputPullUp" => format!("{}.input(1)", obj),
                        _ => format!("{}.input(2)", obj),
                    },
                    T::Pin,
                ))
            }
            "high" | "low" | "toggle" => {
                self.args_n(line, &what, args, 0)?;
                Ok((
                    match method {
                        "high" => format!("{}.write(true)", obj),
                        "low" => format!("{}.write(false)", obj),
                        _ => format!("{}.toggle()", obj),
                    },
                    T::Unit,
                ))
            }
            "write" => {
                self.args_n(line, &what, args, 1)?;
                let v = self.arg(cx, &what, &args[0], T::Bool)?;
                Ok((format!("{}.write({})", obj, v), T::Unit))
            }
            "read" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.read()", obj), T::Bool))
            }
            "onChange" | "onClick" | "onDblClick" | "onPress" | "onRelease" | "onEdge" => {
                // onEdge("rising" | "falling" | "both", handler) has the edge first
                let (edge, rest) = if method == "onEdge" {
                    match args.first() {
                        Some(Expr::Str(s)) if matches!(s.as_str(), "both" | "change") => (0, &args[1..]),
                        Some(Expr::Str(_)) => {
                            return Err(self.unsupported(line, "pin.onEdge for one edge only (use \"both\", or onPress / onRelease for a button)"));
                        }
                        _ => return Err(self.err(line, "pin.onEdge needs \"both\" as a string literal, then the handler")),
                    }
                } else {
                    (0, args)
                };
                let _ = edge;
                if rest.is_empty() || rest.len() > 2 {
                    return Err(self.err(line, format!("{} takes a handler and optionally {{ interrupt, debounce, window }}", what)));
                }
                let o = self.options(line, &what, rest.get(1), &["interrupt", "debounce", "window"])?;
                let interrupt = match o.get("interrupt") {
                    None | Some(Expr::Bool(true)) => true,
                    Some(Expr::Bool(false)) => false,
                    Some(_) => return Err(self.err(line, "option 'interrupt' is true or false (a literal)")),
                };
                let ms = |c: &Self, key: &str, default: i64| -> Result<i64, String> {
                    match o.get(key) {
                        None => Ok(default),
                        Some(Expr::Duration(ns)) => Ok(*ns / 1_000_000),
                        Some(Expr::Int(n)) => Ok(*n),
                        Some(Expr::Bool(true)) => Ok(20),
                        Some(Expr::Bool(false)) => Ok(0),
                        Some(_) => Err(c.err(line, format!("option '{}' is a duration (e.g. 20ms), as a literal", key))),
                    }
                };
                // a button bounces: its events are debounced; a raw change only when asked
                let raw = matches!(method, "onChange" | "onEdge");
                let quiet = ms(self, "debounce", if raw { 0 } else { 20 })?;
                let window = ms(self, "window", 400)?;
                if method != "onDblClick" && o.contains_key("window") {
                    return Err(self.err(line, "'window' is the time between the two clicks of pin.onDblClick"));
                }
                if !(0..=2000).contains(&quiet) || !(50..=5000).contains(&window) {
                    return Err(self.err(line, "debounce: 0..2s, window: 50ms..5s"));
                }
                if self.gestures >= MAX_GESTURES {
                    return Err(self.err(line, format!("at most {} watched pins on the mbed backend", MAX_GESTURES)));
                }
                let slot = self.handler(cx, &rest[0])?;
                self.gestures += 1;
                // kind: 1 change, 2 click (released after a press), 3 double click,
                // 4 pressed, 5 released; buttons get a pull-up
                let (kind, pull) = match method {
                    "onChange" | "onEdge" => (1, 0),
                    "onClick" => (2, 1),
                    "onDblClick" => (3, 1),
                    "onPress" => (4, 1),
                    _ => (5, 1),
                };
                Ok((format!("fg::on_gesture({}, {}, {}, {}, {}, {}, {})", obj, kind, slot, interrupt, pull, quiet, window), T::Unit))
            }
            other => Err(self.unsupported(line, &format!("pin.{}", other))),
        }
    }
}

/// Writes the Mbed OS project of `p` to `dir`.
pub fn write_project(dir: &Path, p: &Project, source_name: &str) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    let app = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "fogu-app".into());
    let app: String = app.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let cmake = format!(
        "# Generated by fogu-mcu from {src}. Build with Mbed's tools:\n\
         #   mbed-tools deploy && mbed-tools compile -m {target} -t GCC_ARM\n\
         cmake_minimum_required(VERSION 3.19.0)\n\n\
         set(MBED_PATH ${{CMAKE_CURRENT_SOURCE_DIR}}/mbed-os CACHE INTERNAL \"\")\n\
         set(MBED_CONFIG_PATH ${{CMAKE_CURRENT_BINARY_DIR}} CACHE INTERNAL \"\")\n\
         set(APP_TARGET {app})\n\n\
         include(${{MBED_PATH}}/tools/cmake/app.cmake)\n\n\
         project(${{APP_TARGET}})\n\n\
         add_subdirectory(${{MBED_PATH}})\n\n\
         add_executable(${{APP_TARGET}} main.cpp)\n\n\
         target_link_libraries(${{APP_TARGET}} mbed-os)\n\n\
         mbed_set_post_build(${{APP_TARGET}})\n\n\
         option(VERBOSE_BUILD \"Have a verbose build process\")\n\
         if(VERBOSE_BUILD)\n    set(CMAKE_VERBOSE_MAKEFILE ON)\nendif()\n",
        src = source_name,
        target = p.target,
        app = app
    );
    // print goes to the board's USB serial port, as on the other boards: 115200 8N1
    let app_json = "{\n    \"target_overrides\": {\n        \"*\": {\n            \"platform.stdio-baud-rate\": 115200,\n            \"platform.stdio-convert-newlines\": false,\n            \"target.printf_lib\": \"std\"\n        }\n    }\n}\n";
    let readme = format!(
        "Mbed OS 6 project generated by fogu-mcu from {src} for {target}.\n\n\
         Build and flash (Mbed CLI 2, with the Arm GNU toolchain installed):\n\n\
         \x20   pip install mbed-tools\n\
         \x20   mbed-tools deploy                          # downloads Mbed OS into mbed-os/\n\
         \x20   mbed-tools compile -m {target} -t GCC_ARM --flash --sterm\n\n\
         Or import this folder in Mbed Studio / Keil Studio Cloud and press Build.\n\n\
         main.cpp is generated: change {src} and run `fogu mcu mbed {src}` again.\n\
         fogu_mbed.h is the runtime (checked arithmetic, str, pins, events).\n\n\
         Note: Arm retired Mbed OS in July 2026. Its last release (6.17) still builds\n\
         and runs; the default backend of fogu-mcu (`fogu mcu build`) needs neither\n\
         Mbed OS nor a C++ toolchain and supports the same boards.\n",
        src = source_name,
        target = p.target
    );
    let files: [(&str, &str); 6] = [
        ("main.cpp", &p.main_cpp),
        ("fogu_mbed.h", RUNTIME_H),
        ("CMakeLists.txt", &cmake),
        ("mbed_app.json", app_json),
        ("mbed-os.lib", &format!("{}\n", MBED_OS)),
        ("README.txt", &readme),
    ];
    let mut written = Vec::new();
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::write(&path, text).map_err(|e| format!("{}: {}", path.display(), e))?;
        written.push(name.to_string());
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chips;

    fn comp(src: &str) -> Result<String, String> {
        compile(src, "t.fg", chips::board("nucleo-f401re").unwrap()).map(|p| p.main_cpp)
    }

    #[test]
    fn blink() {
        let cpp = comp("import mcu from \"mcu\"\nconst led = mcu.led().output()\nlet n = 0\nloop {\n  led.toggle()\n  n += 1\n  print(`tick ${n}`)\n  mcu.delay(500ms)\n}\n").unwrap();
        assert!(cpp.contains("static fg::Pin g_led;"), "{}", cpp);
        assert!(cpp.contains("g_led = fg::Pin(LED1).output();"), "{}", cpp);
        assert!(cpp.contains("g_n = fg::add(g_n, INT32_C(1), 6);"), "{}", cpp);
        assert!(cpp.contains("fg::print_lit(\"tick \"), fg::print_int(g_n), fg::newline()"), "{}", cpp);
        assert!(cpp.contains("fg::delay_ms(INT32_C(500));"), "{}", cpp);
        assert!(cpp.contains("fg::poll();"), "loops poll the event handlers: {}", cpp);
    }

    #[test]
    fn functions_bits_sized_and_char() {
        let cpp = comp("fn mix(a: uint8, v: int): int16 { return int16(uint8(a ^ v) * 3) }\nlet b: uint8 = 200\nlet c: char = \"A\"\nprint(mix(b, 1 << 3), c.code(), char(66), ~b & 15)\n").unwrap();
        assert!(cpp.contains("static int32_t f_mix(int32_t v_a, int32_t v_v)"), "{}", cpp);
        assert!(cpp.contains("fg::range(INT32_C(200), 0, 255, 2)"), "{}", cpp);
        assert!(cpp.contains("f_mix(fg::range(g_b, 0, 255, 4), fg::shl(INT32_C(1), INT32_C(3), 4))"), "{}", cpp);
        assert!(cpp.contains("fg::one_char(fg::Str(\"A\", 3), 3)"), "{}", cpp);
        assert!(cpp.contains("fg::Str::of_code(INT32_C(66), 4)"), "{}", cpp);
        assert!(cpp.contains("return fg::range("), "{}", cpp);
        assert!(cpp.contains("fg::fail(fg::E_NO_RETURN"), "{}", cpp);
    }

    #[test]
    fn gestures_and_timers() {
        let cpp = comp("import mcu from \"mcu\"\nlet n = 0\nconst b = mcu.button()\nb.onClick(() => { n += 1 })\nb.onDblClick(() => { n += 2 }, { window: 300ms })\nb.onChange(() => { n += 4 }, { interrupt: false, debounce: 5ms })\nmcu.every(1s, () => { print(n) })\n").unwrap();
        assert!(cpp.contains("#define FG_HANDLERS 4"), "{}", cpp);
        assert!(cpp.contains("#define FG_GESTURES 3"), "{}", cpp);
        assert!(cpp.contains("fg::on_gesture(g_b, 2, 0, true, 1, 20, 400)"), "{}", cpp);
        assert!(cpp.contains("fg::on_gesture(g_b, 3, 1, true, 1, 20, 300)"), "{}", cpp);
        assert!(cpp.contains("fg::on_gesture(g_b, 1, 2, false, 0, 5, 400)"), "{}", cpp);
        assert!(cpp.contains("fg::every(INT32_C(1000), 3)"), "{}", cpp);
        assert!(cpp.contains("if (bits & (1u << 3)) { f_handler4(); }"), "{}", cpp);
    }

    /// The generated C++ is compiled with the host's g++ against the Mbed
    /// stand-in (`tests/mbed-mock/mbed.h`) and run: the self-test must print
    /// what it prints on the emulated boards. Skipped where there is no g++.
    #[test]
    fn generated_project_runs_on_the_host() {
        use std::process::Command;
        if Command::new("g++").arg("--version").output().is_err() {
            eprintln!("skipped: no g++");
            return;
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mock = root.join("..").join("tests").join("mbed-mock");
        let dir = std::env::temp_dir().join(format!("fogu-mbed-test-{}", std::process::id()));
        let run = |example: &str, seconds: &str, events: &str| -> String {
            let src = root.join("..").join("examples").join(example);
            let text = std::fs::read_to_string(&src).unwrap();
            let p = compile(&text, example, chips::board("nucleo-f401re").unwrap()).unwrap();
            let out = dir.join(example.trim_end_matches(".fg"));
            write_project(&out, &p, example).unwrap();
            let exe = out.join("app");
            let cc = Command::new("g++")
                .args(["-std=c++17", "-Wall", "-Wextra", "-Werror", "-I"])
                .arg(&mock)
                .arg("-I")
                .arg(&out)
                .arg(out.join("main.cpp"))
                .arg("-o")
                .arg(&exe)
                .output()
                .unwrap();
            assert!(cc.status.success(), "g++ failed for {}:\n{}", example, String::from_utf8_lossy(&cc.stderr));
            let r = Command::new(&exe).env("FOGU_MOCK_SECONDS", seconds).env("FOGU_MOCK_EVENTS", events).output().unwrap();
            String::from_utf8_lossy(&r.stdout).replace("\r\n", "\n")
        };
        let out = run("36-bits-sized-selftest.fg", "1", "");
        assert!(out.contains("29 ok, 0 failed"), "{}", out);
        assert!(out.contains("runtime error at 36-bits-sized-selftest.fg:95: value out of range for its sized type"), "{}", out);
        // one click (with contact bounce), then a double click
        let out = run(
            "35-gestures-bits-sized.fg",
            "3",
            "500:BUTTON1:0,501:BUTTON1:1,502:BUTTON1:0,560:BUTTON1:1,561:BUTTON1:0,562:BUTTON1:1,1500:BUTTON1:0,1560:BUTTON1:1,1700:BUTTON1:0,1760:BUTTON1:1",
        );
        for want in ["click 1 (checksum 31)", "click 2 (checksum 131)", "click 3 (checksum 128)", "double click", "the button reads false", "LED toggled 3 time(s)"] {
            assert!(out.contains(want), "missing {:?} in:\n{}", want, out);
        }
        assert_eq!(out.matches("double click").count(), 1, "{}", out);
        assert!(!out.contains("click 4"), "{}", out);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_it_does_not_cover_is_an_error() {
        let e = comp("import mcu from \"mcu\"\nconst a = mcu.adc(\"PA0\")\n").unwrap_err();
        assert!(e.contains("t.fg:2") && e.contains("not available on the mbed backend"), "{}", e);
        let e = comp("let x = 1.5\n").unwrap_err();
        assert!(e.contains("floats are not supported"), "{}", e);
        let e = compile("print(1)\n", "t.fg", chips::board("uno").unwrap()).err().unwrap();
        assert!(e.contains("not a board of the mbed platform"), "{}", e);
    }
}
