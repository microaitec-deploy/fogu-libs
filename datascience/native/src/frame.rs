//! Data frames (`datascience/dataframe`): tables in the style of pandas — a
//! port of the old `fogu:dataframe` module onto JSON values. CSV parsing and
//! writing, JSON output and charts are done on the Fogu side (with the native
//! `fogu:csv`, `fogu:json` and `fogu:plot` modules) so they behave exactly as before.

use std::collections::HashMap;

use crate::{J, Obj, R, display, display_float, fnum, get, is_float, is_num, key, max_args, num, number_value, put, str_arg, truthy, type_name};

#[derive(Clone, Default)]
pub struct Frame {
    pub names: Vec<String>,
    pub cols: Vec<Vec<J>>,
}

fn wrap(f: Frame) -> J {
    put(Obj::Frame(f))
}

fn frame_of(v: &J, what: &str) -> Result<Frame, String> {
    if let Some(o) = get(v) {
        if let Obj::Frame(f) = &*o {
            return Ok(f.clone());
        }
    }
    Err(format!("{}: expected a DataFrame, got '{}'", what, type_name(v)))
}

fn columns_opt(v: Option<&J>) -> Option<Vec<String>> {
    match v {
        Some(J::Object(m)) => match m.get("columns") {
            Some(J::Array(l)) => Some(l.iter().map(display).collect()),
            _ => None,
        },
        _ => None,
    }
}

pub fn module(name: &str, a: &[J]) -> R {
    match name {
        // df.from(rows | { column: [values] }, { columns })
        "from" => {
            crate::min_args(a, 1, "df.from")?;
            max_args(a, 2, "df.from")?;
            let cols = columns_opt(crate::opt_arg(a, 1));
            Ok(wrap(Frame::from_value(&a[0], cols)?))
        }
        // readText(path, what) — the file's text (errors as in the old module)
        "readText" => {
            let path = str_arg(a, 0, "df.readText")?;
            let what = str_arg(a, 1, "df.readText").unwrap_or_else(|_| "df.readCsv".into());
            std::fs::read_to_string(&path).map(J::from).map_err(|e| io_err!("{}: {}: {}", what, path, e))
        }
        // writeText(path, text, what)
        "writeText" => {
            let path = str_arg(a, 0, "df.writeText")?;
            let text = str_arg(a, 1, "df.writeText")?;
            let what = str_arg(a, 2, "df.writeText").unwrap_or_else(|_| "toCsv".into());
            std::fs::write(&path, text).map(|_| J::Null).map_err(|e| io_err!("{}: {}: {}", what, path, e))
        }
        "readJson" => {
            crate::min_args(a, 1, "df.readJson")?;
            max_args(a, 1, "df.readJson")?;
            let path = str_arg(a, 0, "df.readJson")?;
            let text = std::fs::read_to_string(&path).map_err(|e| io_err!("df.readJson: {}: {}", path, e))?;
            let v: J = serde_json::from_str(&text).map_err(|e| io_err!("df.readJson: {}: {}", path, e))?;
            Ok(wrap(Frame::from_value(&v, None)?))
        }
        // df.concat([frames]) — rows of all frames (columns are unioned)
        "concat" => {
            let Some(J::Array(l)) = a.first() else { return Err("df.concat: expects a list of frames".into()) };
            let frames: Vec<Frame> = l.iter().map(|v| frame_of(v, "df.concat")).collect::<Result<_, _>>()?;
            let mut out = Frame::default();
            for f in &frames {
                out = out.concat(f);
            }
            Ok(wrap(out))
        }
        _ => Err(format!("df: unknown function '{}'", name)),
    }
}

/// Total order for sorting: nil < numbers < strings < others.
fn cmp(a: &J, b: &J) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (a, b) {
        (J::Null, J::Null) => Equal,
        (J::Null, _) => Less,
        (_, J::Null) => Greater,
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Equal),
            (Some(_), None) => Less,
            (None, Some(_)) => Greater,
            _ => display(a).cmp(&display(b)),
        },
    }
}

impl Frame {
    pub fn rows(&self) -> usize {
        self.cols.first().map_or(0, Vec::len)
    }

    fn from_value(v: &J, order: Option<Vec<String>>) -> Result<Frame, String> {
        if let Ok(f) = frame_of(v, "") {
            return Ok(f);
        }
        match v {
            // list of maps (or of lists with `columns`)
            J::Array(rows) => {
                let mut names: Vec<String> = order.clone().unwrap_or_default();
                for r in rows {
                    if let J::Object(m) = r {
                        let mut keys: Vec<String> = m.keys().filter(|k| !names.contains(k)).cloned().collect();
                        keys.sort();
                        names.extend(keys);
                    }
                }
                if rows.iter().all(J::is_array) && !rows.is_empty() {
                    let width = rows.iter().map(|r| r.as_array().map_or(0, Vec::len)).max().unwrap_or(0);
                    let names: Vec<String> = match order {
                        Some(o) if o.len() == width => o,
                        _ => (0..width).map(|i| format!("c{}", i)).collect(),
                    };
                    let mut cols = vec![Vec::with_capacity(rows.len()); width];
                    for r in rows {
                        let x = r.as_array().unwrap();
                        for (j, c) in cols.iter_mut().enumerate() {
                            c.push(x.get(j).cloned().unwrap_or(J::Null));
                        }
                    }
                    return Ok(Frame { names, cols });
                }
                let mut cols = vec![Vec::with_capacity(rows.len()); names.len()];
                for (i, r) in rows.iter().enumerate() {
                    let J::Object(m) = r else {
                        return Err(format!("df.from: row {} is not a map", i));
                    };
                    for (j, n) in names.iter().enumerate() {
                        cols[j].push(m.get(n).cloned().unwrap_or(J::Null));
                    }
                }
                Ok(Frame { names, cols })
            }
            // { column: [values] }
            J::Object(m) => {
                let mut names: Vec<String> = order.unwrap_or_default().into_iter().filter(|n| m.contains_key(n)).collect();
                let mut rest: Vec<String> = m.keys().filter(|k| !names.contains(k)).cloned().collect();
                rest.sort();
                names.extend(rest);
                let mut cols = Vec::new();
                let mut len = None;
                for n in &names {
                    let c = match &m[n] {
                        J::Array(l) => l.clone(),
                        other => return Err(format!("df.from: column '{}' must be a list, got '{}'", n, type_name(other))),
                    };
                    if *len.get_or_insert(c.len()) != c.len() {
                        return Err(format!("df.from: column '{}' has {} values, expected {}", n, c.len(), len.unwrap()));
                    }
                    cols.push(c);
                }
                Ok(Frame { names, cols })
            }
            other => Err(format!("df.from: expects a list of rows or a map of columns, got '{}'", type_name(other))),
        }
    }

    fn idx(&self, name: &str, what: &str) -> Result<usize, String> {
        self.names
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| format!("{}: no column '{}' (columns: {})", what, name, self.names.join(", ")))
    }

    fn take(&self, rows: &[usize]) -> Frame {
        Frame { names: self.names.clone(), cols: self.cols.iter().map(|c| rows.iter().map(|&i| c[i].clone()).collect()).collect() }
    }

    fn row_map(&self, i: usize) -> J {
        J::Object(self.names.iter().zip(&self.cols).map(|(n, c)| (n.clone(), c[i].clone())).collect())
    }

    fn concat(&self, other: &Frame) -> Frame {
        let mut names = self.names.clone();
        for n in &other.names {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
        let (r1, r2) = (self.rows(), other.rows());
        let cols = names
            .iter()
            .map(|n| {
                let mut c = match self.names.iter().position(|x| x == n) {
                    Some(j) => self.cols[j].clone(),
                    None => vec![J::Null; r1],
                };
                match other.names.iter().position(|x| x == n) {
                    Some(j) => c.extend(other.cols[j].iter().cloned()),
                    None => c.extend(std::iter::repeat_n(J::Null, r2)),
                }
                c
            })
            .collect();
        Frame { names, cols }
    }

    pub fn table(&self, max_rows: usize) -> String {
        let n = self.rows();
        let shown: Vec<usize> = if n <= max_rows { (0..n).collect() } else { (0..max_rows / 2).chain(n - max_rows / 2..n).collect() };
        let cell = |v: &J| -> String {
            let s = match v {
                J::Null => "nil".into(),
                _ if is_float(v) => {
                    let f = num(v).unwrap_or(0.0);
                    display_float((f * 1e4).round() / 1e4)
                }
                other => display(other),
            };
            if s.chars().count() > 24 { format!("{}…", s.chars().take(23).collect::<String>()) } else { s }
        };
        let idx_w = n.saturating_sub(1).to_string().len().max(1);
        let mut widths: Vec<usize> = self.names.iter().map(|x| x.chars().count()).collect();
        let cells: Vec<Vec<String>> = shown.iter().map(|&i| self.cols.iter().map(|c| cell(&c[i])).collect()).collect();
        for r in &cells {
            for (j, c) in r.iter().enumerate() {
                widths[j] = widths[j].max(c.chars().count());
            }
        }
        let numeric: Vec<bool> = self.cols.iter().map(|c| c.iter().all(|v| is_num(v) || v.is_null())).collect();
        let pad = |s: &str, w: usize, right: bool| {
            let fill = " ".repeat(w.saturating_sub(s.chars().count()));
            if right { format!("{}{}", fill, s) } else { format!("{}{}", s, fill) }
        };
        let mut out = String::new();
        out.push_str(&" ".repeat(idx_w));
        for (j, name) in self.names.iter().enumerate() {
            out.push_str("  ");
            out.push_str(&pad(name, widths[j], numeric[j]));
        }
        out.push('\n');
        for (k, r) in cells.iter().enumerate() {
            if n > max_rows && k == max_rows / 2 {
                out.push_str(&format!("{}\n", pad("…", idx_w, true)));
            }
            out.push_str(&pad(&shown[k].to_string(), idx_w, true));
            for (j, c) in r.iter().enumerate() {
                out.push_str("  ");
                out.push_str(&pad(c, widths[j], numeric[j]));
            }
            out.push('\n');
        }
        out.push_str(&format!("[{} rows x {} columns]", n, self.names.len()));
        out
    }
}

// ================= EXPRESSIONS =================

#[derive(Clone, Debug)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Op(String),
    LParen,
    RParen,
    Comma,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() || (ch == '.' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let s = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.' || c[i] == '_') {
                i += 1;
            }
            let t: String = c[s..i].iter().filter(|x| **x != '_').collect();
            out.push(Tok::Num(t.parse().map_err(|_| format!("bad number '{}'", t))?));
        } else if ch == '\'' || ch == '"' {
            let q = ch;
            i += 1;
            let mut s = String::new();
            while i < c.len() && c[i] != q {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                }
                s.push(c[i]);
                i += 1;
            }
            if i >= c.len() {
                return Err("unterminated string".into());
            }
            i += 1;
            out.push(Tok::Str(s));
        } else if ch == '`' {
            let s = i + 1;
            i = s;
            while i < c.len() && c[i] != '`' {
                i += 1;
            }
            out.push(Tok::Ident(c[s..i.min(c.len())].iter().collect()));
            i += 1;
        } else if ch.is_alphabetic() || ch == '_' {
            let s = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push(Tok::Ident(c[s..i].iter().collect()));
        } else if ch == '(' {
            out.push(Tok::LParen);
            i += 1;
        } else if ch == ')' {
            out.push(Tok::RParen);
            i += 1;
        } else if ch == ',' {
            out.push(Tok::Comma);
            i += 1;
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            if ["==", "!=", "<=", ">=", "&&", "||"].contains(&two.as_str()) {
                out.push(Tok::Op(two));
                i += 2;
            } else if "+-*/%<>!".contains(ch) {
                out.push(Tok::Op(ch.to_string()));
                i += 1;
            } else {
                return Err(format!("unexpected character '{}'", ch));
            }
        }
    }
    Ok(out)
}

#[derive(Debug)]
enum Ex {
    Lit(J),
    Col(usize),
    Un(String, Box<Ex>),
    Bin(String, Box<Ex>, Box<Ex>),
    Call(String, Vec<Ex>),
}

struct Parser<'a> {
    t: Vec<Tok>,
    p: usize,
    names: &'a [String],
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.p)
    }

    fn op_prec(&self) -> Option<(String, u8)> {
        let op = match self.peek()? {
            Tok::Op(o) => o.clone(),
            Tok::Ident(w) if w == "and" => "&&".into(),
            Tok::Ident(w) if w == "or" => "||".into(),
            _ => return None,
        };
        let prec = match op.as_str() {
            "||" => 1,
            "&&" => 2,
            "==" | "!=" => 3,
            "<" | "<=" | ">" | ">=" => 4,
            "+" | "-" => 5,
            "*" | "/" | "%" => 6,
            _ => return None,
        };
        Some((op, prec))
    }

    fn expr(&mut self, min: u8) -> Result<Ex, String> {
        let mut lhs = self.unary()?;
        while let Some((op, prec)) = self.op_prec() {
            if prec < min {
                break;
            }
            self.p += 1;
            let rhs = self.expr(prec + 1)?;
            lhs = Ex::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Ex, String> {
        match self.peek().cloned() {
            Some(Tok::Op(o)) if o == "-" || o == "!" => {
                self.p += 1;
                Ok(Ex::Un(o, Box::new(self.unary()?)))
            }
            Some(Tok::Ident(w)) if w == "not" => {
                self.p += 1;
                Ok(Ex::Un("!".into(), Box::new(self.unary()?)))
            }
            _ => self.atom(),
        }
    }

    fn atom(&mut self) -> Result<Ex, String> {
        let t = self.peek().cloned().ok_or("unexpected end of expression")?;
        self.p += 1;
        Ok(match t {
            Tok::Num(n) => Ex::Lit(number_value(n)),
            Tok::Str(s) => Ex::Lit(J::String(s)),
            Tok::LParen => {
                let e = self.expr(0)?;
                match self.peek() {
                    Some(Tok::RParen) => self.p += 1,
                    _ => return Err("missing ')'".into()),
                }
                e
            }
            Tok::Ident(w) => match w.as_str() {
                "true" => Ex::Lit(J::Bool(true)),
                "false" => Ex::Lit(J::Bool(false)),
                "nil" | "null" => Ex::Lit(J::Null),
                _ if matches!(self.peek(), Some(Tok::LParen)) => {
                    self.p += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        loop {
                            args.push(self.expr(0)?);
                            match self.peek() {
                                Some(Tok::Comma) => self.p += 1,
                                _ => break,
                            }
                        }
                    }
                    match self.peek() {
                        Some(Tok::RParen) => self.p += 1,
                        _ => return Err(format!("missing ')' after the arguments of {}", w)),
                    }
                    Ex::Call(w, args)
                }
                _ => Ex::Col(self.names.iter().position(|n| *n == w).ok_or_else(|| format!("no column '{}'", w))?),
            },
            other => return Err(format!("unexpected {:?}", other)),
        })
    }
}

fn compile(src: &str, names: &[String], what: &str) -> Result<Ex, String> {
    let t = lex(src).map_err(|e| format!("{}: {} in \"{}\"", what, e, src))?;
    let mut p = Parser { t, p: 0, names };
    let e = p.expr(0).map_err(|e| format!("{}: {} in \"{}\"", what, e, src))?;
    if p.p != p.t.len() {
        return Err(format!("{}: unexpected {:?} in \"{}\"", what, p.t[p.p], src));
    }
    Ok(e)
}

fn eval(e: &Ex, f: &Frame, row: usize) -> J {
    match e {
        Ex::Lit(v) => v.clone(),
        Ex::Col(j) => f.cols[*j][row].clone(),
        Ex::Un(op, x) => {
            let v = eval(x, f, row);
            match op.as_str() {
                "-" => num(&v).map_or(J::Null, |n| number_value(-n)),
                _ => J::Bool(!truthy(&v)),
            }
        }
        Ex::Bin(op, a, b) => {
            if op == "&&" {
                return J::Bool(truthy(&eval(a, f, row)) && truthy(&eval(b, f, row)));
            }
            if op == "||" {
                return J::Bool(truthy(&eval(a, f, row)) || truthy(&eval(b, f, row)));
            }
            let (x, y) = (eval(a, f, row), eval(b, f, row));
            match op.as_str() {
                "==" => J::Bool(cmp(&x, &y).is_eq() && x.is_null() == y.is_null()),
                "!=" => J::Bool(!(cmp(&x, &y).is_eq() && x.is_null() == y.is_null())),
                "<" | "<=" | ">" | ">=" => {
                    if x.is_null() || y.is_null() {
                        return J::Bool(false);
                    }
                    let o = cmp(&x, &y);
                    J::Bool(match op.as_str() {
                        "<" => o.is_lt(),
                        "<=" => o.is_le(),
                        ">" => o.is_gt(),
                        _ => o.is_ge(),
                    })
                }
                "+" if x.is_string() || y.is_string() => J::String(format!("{}{}", display(&x), display(&y))),
                _ => match (num(&x), num(&y)) {
                    (Some(p), Some(q)) => match op.as_str() {
                        "+" => number_value(p + q),
                        "-" => number_value(p - q),
                        "*" => number_value(p * q),
                        "/" => {
                            if q == 0.0 {
                                J::Null
                            } else {
                                fnum(p / q)
                            }
                        }
                        _ => {
                            if q == 0.0 {
                                J::Null
                            } else {
                                number_value(p.rem_euclid(q))
                            }
                        }
                    },
                    _ => J::Null,
                },
            }
        }
        Ex::Call(name, args) => {
            let v: Vec<J> = args.iter().map(|a| eval(a, f, row)).collect();
            let s = |i: usize| v.get(i).map(display).unwrap_or_default();
            match name.as_str() {
                "abs" => v.first().and_then(num).map_or(J::Null, |n| number_value(n.abs())),
                "round" => {
                    let d = v.get(1).and_then(num).unwrap_or(0.0) as i32;
                    let p = 10f64.powi(d);
                    v.first().and_then(num).map_or(J::Null, |n| number_value((n * p).round() / p))
                }
                "floor" => v.first().and_then(num).map_or(J::Null, |n| number_value(n.floor())),
                "sqrt" => v.first().and_then(num).map_or(J::Null, |n| fnum(n.sqrt())),
                "lower" => J::String(s(0).to_lowercase()),
                "upper" => J::String(s(0).to_uppercase()),
                "trim" => J::String(s(0).trim().to_string()),
                "len" => J::from(s(0).chars().count()),
                "contains" => J::Bool(s(0).contains(&s(1))),
                "startsWith" => J::Bool(s(0).starts_with(&s(1))),
                "endsWith" => J::Bool(s(0).ends_with(&s(1))),
                "isNil" | "isNull" => J::Bool(matches!(v.first(), Some(J::Null) | None)),
                "coalesce" => v.into_iter().find(|x| !x.is_null()).unwrap_or(J::Null),
                "str" => J::String(s(0)),
                "num" => s(0).trim().parse::<f64>().map_or(J::Null, number_value),
                "in" => J::Bool(v.iter().skip(1).any(|x| cmp(x, &v[0]).is_eq())),
                "if" => {
                    if v.first().is_some_and(truthy) {
                        v.get(1).cloned().unwrap_or(J::Null)
                    } else {
                        v.get(2).cloned().unwrap_or(J::Null)
                    }
                }
                "min" => v.iter().filter_map(num).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x)))).map_or(J::Null, number_value),
                "max" => v.iter().filter_map(num).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x)))).map_or(J::Null, number_value),
                _ => J::Null,
            }
        }
    }
}

const FUNCS: &[&str] = &[
    "abs", "round", "floor", "sqrt", "lower", "upper", "trim", "len", "contains", "startsWith", "endsWith", "isNil", "isNull",
    "coalesce", "str", "num", "in", "if", "min", "max",
];

fn check_funcs(e: &Ex, what: &str) -> Result<(), String> {
    match e {
        Ex::Call(n, args) => {
            if !FUNCS.contains(&n.as_str()) {
                return Err(format!("{}: unknown function '{}' ({})", what, n, FUNCS.join(" ")));
            }
            args.iter().try_for_each(|a| check_funcs(a, what))
        }
        Ex::Un(_, x) => check_funcs(x, what),
        Ex::Bin(_, a, b) => check_funcs(a, what).and(check_funcs(b, what)),
        _ => Ok(()),
    }
}

// ================= AGGREGATION =================

fn aggregate(vals: &[J], how: &str, what: &str) -> R {
    let nums: Vec<f64> = vals.iter().filter_map(num).collect();
    let mean = || if nums.is_empty() { None } else { Some(nums.iter().sum::<f64>() / nums.len() as f64) };
    Ok(match how {
        "count" => J::from(vals.iter().filter(|v| !v.is_null()).count()),
        "size" => J::from(vals.len()),
        "sum" => number_value(nums.iter().sum()),
        "mean" | "avg" => mean().map_or(J::Null, fnum),
        "median" => {
            if nums.is_empty() {
                J::Null
            } else {
                let mut s = nums.clone();
                s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let m = s.len() / 2;
                number_value(if s.len() % 2 == 0 { (s[m - 1] + s[m]) / 2.0 } else { s[m] })
            }
        }
        "min" => vals.iter().filter(|v| !v.is_null()).min_by(|a, b| cmp(a, b)).cloned().unwrap_or(J::Null),
        "max" => vals.iter().filter(|v| !v.is_null()).max_by(|a, b| cmp(a, b)).cloned().unwrap_or(J::Null),
        "std" | "var" => match mean() {
            Some(m) if nums.len() > 1 => {
                let var = nums.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (nums.len() - 1) as f64;
                fnum(if how == "std" { var.sqrt() } else { var })
            }
            _ => J::Null,
        },
        "first" => vals.first().cloned().unwrap_or(J::Null),
        "last" => vals.last().cloned().unwrap_or(J::Null),
        "list" => J::Array(vals.to_vec()),
        "nunique" => {
            let mut k: Vec<String> = vals.iter().map(key).collect();
            k.sort();
            k.dedup();
            J::from(k.len())
        }
        other => return Err(format!("{}: unknown aggregation '{}' (count size sum mean median min max std var first last list nunique)", what, other)),
    })
}

fn names_arg(v: Option<&J>) -> Vec<String> {
    match v {
        Some(J::Array(l)) => l.iter().map(display).collect(),
        Some(J::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

// ================= SQL (in-memory SQLite) =================

#[derive(Clone)]
#[cfg_attr(not(feature = "sql"), allow(dead_code))]
enum Cell {
    Nil,
    Int(i64),
    Real(f64),
    Text(String),
}

fn to_cell(v: &J) -> Cell {
    match v {
        J::Null => Cell::Nil,
        J::Bool(b) => Cell::Int(*b as i64),
        J::Number(n) if !n.is_f64() => n.as_i64().map_or_else(|| Cell::Real(n.as_f64().unwrap_or(0.0)), Cell::Int),
        _ if is_float(v) => Cell::Real(num(v).unwrap_or(0.0)),
        J::String(s) => Cell::Text(s.clone()),
        other => Cell::Text(display(other)),
    }
}

type Table = (String, Vec<String>, Vec<Vec<Cell>>);

#[cfg(not(feature = "sql"))]
fn run_sql(_tables: Vec<Table>, _query: String) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    Err(io_err!("df.sql: this build of the datascience library has no SQL support (build it with the 'sql' feature)"))
}

#[cfg(feature = "sql")]
fn run_sql(tables: Vec<Table>, query: String) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    use rusqlite::types::{Value as SV, ValueRef};
    // the old module used sqlx: keep its message format
    fn fail(e: rusqlite::Error) -> String {
        match &e {
            rusqlite::Error::SqliteFailure(f, msg) => {
                io_err!("df.sql: error returned from database: (code: {}) {}", f.extended_code, msg.clone().unwrap_or_else(|| f.to_string()))
            }
            rusqlite::Error::SqlInputError { error, msg, .. } => {
                io_err!("df.sql: error returned from database: (code: {}) {}", error.extended_code, msg)
            }
            _ => io_err!("df.sql: {}", e),
        }
    }
    let mut conn = rusqlite::Connection::open_in_memory().map_err(fail)?;
    for (name, cols, data) in &tables {
        let decl: Vec<String> = cols.iter().map(|c| format!("\"{}\"", c.replace('"', "\"\""))).collect();
        conn.execute(&format!("CREATE TABLE \"{}\" ({})", name, decl.join(", ")), []).map_err(fail)?;
        let marks = vec!["?"; cols.len()].join(", ");
        let tx = conn.transaction().map_err(fail)?;
        {
            let mut st = tx.prepare(&format!("INSERT INTO \"{}\" VALUES ({})", name, marks)).map_err(fail)?;
            for row in data {
                let vals: Vec<SV> = row
                    .iter()
                    .map(|c| match c {
                        Cell::Nil => SV::Null,
                        Cell::Int(n) => SV::Integer(*n),
                        Cell::Real(f) => SV::Real(*f),
                        Cell::Text(s) => SV::Text(s.clone()),
                    })
                    .collect();
                st.execute(rusqlite::params_from_iter(vals)).map_err(fail)?;
            }
        }
        tx.commit().map_err(fail)?;
    }
    let mut st = conn.prepare(&query).map_err(fail)?;
    let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
    let ncols = names.len();
    let mut rows = st.query([]).map_err(fail)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(fail)? {
        let mut cells = Vec::with_capacity(ncols);
        for i in 0..ncols {
            cells.push(match r.get_ref(i).map_err(fail)? {
                ValueRef::Null => Cell::Nil,
                ValueRef::Integer(n) => Cell::Int(n),
                ValueRef::Real(f) => Cell::Real(f),
                ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).into_owned()),
                ValueRef::Blob(b) => Cell::Text(String::from_utf8_lossy(b).into_owned()),
            });
        }
        out.push(cells);
    }
    // like the old module: no rows → no columns
    Ok((if out.is_empty() { Vec::new() } else { names }, out))
}

// ================= THE OBJECT =================

/// `frame.<method>(this, args…)`.
pub fn method(this: &J, method: &str, a: &[J]) -> R {
    let obj = get(this).ok_or_else(|| format!("{}: the frame was released (or is not a DataFrame)", method))?;
    let Obj::Frame(f) = &*obj else { return Err(format!("{}: expected a DataFrame, got '{}'", method, type_name(this))) };
    f.call(method, a)
}

impl Frame {
    fn call(&self, method: &str, a: &[J]) -> R {
        let n = self.rows();
        let int = |i: usize, d: usize| -> usize {
            match a.get(i) {
                Some(v) if crate::is_int(v) && v.as_i64().is_some_and(|x| x >= 0) => v.as_i64().unwrap() as usize,
                _ => d,
            }
        };
        match method {
            "head" => Ok(wrap(self.take(&(0..int(0, 5).min(n)).collect::<Vec<_>>()))),
            "tail" => Ok(wrap(self.take(&(n.saturating_sub(int(0, 5))..n).collect::<Vec<_>>()))),
            "slice" => {
                let (s, e) = (int(0, 0).min(n), int(1, n).min(n));
                Ok(wrap(self.take(&(s..e.max(s)).collect::<Vec<_>>())))
            }
            "row" => {
                let i = int(0, usize::MAX);
                if i >= n {
                    return Err(format!("row: index out of range (rows: {})", n));
                }
                Ok(self.row_map(i))
            }
            "toRows" => Ok(J::Array((0..n).map(|i| self.row_map(i)).collect())),
            "toMap" => Ok(J::Object(self.names.iter().zip(&self.cols).map(|(k, c)| (k.clone(), J::Array(c.clone()))).collect())),
            "toString" => Ok(J::String(self.table(int(0, 20).max(2)))),
            // col(name) → list · array(columns?) → a 2-D array
            "col" => Ok(J::Array(self.cols[self.idx(&str_arg(a, 0, "col")?, "col")?].clone())),
            "array" => {
                let names = if a.is_empty() { self.names.clone() } else { a.iter().flat_map(|v| names_arg(Some(v))).collect() };
                let idx: Vec<usize> = names.iter().map(|c| self.idx(c, "array")).collect::<Result<_, _>>()?;
                let data: Vec<f64> =
                    (0..n).flat_map(|i| idx.iter().map(move |&j| (i, j))).map(|(i, j)| num(&self.cols[j][i]).unwrap_or(f64::NAN)).collect();
                Ok(crate::array::wrap(ndarray::ArrayD::from_shape_vec(ndarray::IxDyn(&[n, idx.len()]), data).map_err(|e| e.to_string())?))
            }
            "select" => {
                let names: Vec<String> = a.iter().flat_map(|v| names_arg(Some(v))).collect();
                let idx: Vec<usize> = names.iter().map(|c| self.idx(c, "select")).collect::<Result<_, _>>()?;
                Ok(wrap(Frame { names, cols: idx.iter().map(|&j| self.cols[j].clone()).collect() }))
            }
            "drop" => {
                let names: Vec<String> = a.iter().flat_map(|v| names_arg(Some(v))).collect();
                for c in &names {
                    self.idx(c, "drop")?;
                }
                let keep: Vec<usize> = (0..self.names.len()).filter(|&j| !names.contains(&self.names[j])).collect();
                Ok(wrap(Frame { names: keep.iter().map(|&j| self.names[j].clone()).collect(), cols: keep.iter().map(|&j| self.cols[j].clone()).collect() }))
            }
            "rename" => {
                let Some(J::Object(m)) = a.first() else { return Err("rename({ old: \"new\" })".into()) };
                for k in m.keys() {
                    self.idx(k, "rename")?;
                }
                let names = self.names.iter().map(|x| m.get(x).map_or(x.clone(), display)).collect();
                Ok(wrap(Frame { names, cols: self.cols.clone() }))
            }
            // filter("expression") — rows where it is true
            "filter" | "where" => {
                let e = compile(&str_arg(a, 0, method)?, &self.names, method)?;
                check_funcs(&e, method)?;
                let rows: Vec<usize> = (0..n).filter(|&i| truthy(&eval(&e, self, i))).collect();
                Ok(wrap(self.take(&rows)))
            }
            // withColumn(name, "expression" | list | value)
            "withColumn" | "assign" => {
                let name = str_arg(a, 0, method)?;
                let col: Vec<J> = match a.get(1) {
                    Some(J::String(src)) => {
                        let e = compile(src, &self.names, method)?;
                        check_funcs(&e, method)?;
                        (0..n).map(|i| eval(&e, self, i)).collect()
                    }
                    Some(J::Array(l)) => {
                        if l.len() != n {
                            return Err(format!("{}: the list has {} values, the frame has {} rows", method, l.len(), n));
                        }
                        l.clone()
                    }
                    Some(v) => vec![v.clone(); n],
                    None => return Err(format!("{}(name, expression | list | value)", method)),
                };
                let mut f = self.clone();
                match f.names.iter().position(|x| *x == name) {
                    Some(j) => f.cols[j] = col,
                    None => {
                        f.names.push(name);
                        f.cols.push(col);
                    }
                }
                Ok(wrap(f))
            }
            // sort(column | [columns], { desc })
            "sort" => {
                let names = names_arg(a.first());
                let idx: Vec<usize> = names.iter().map(|c| self.idx(c, "sort")).collect::<Result<_, _>>()?;
                let desc = matches!(a.get(1), Some(J::Object(m)) if m.get("desc").is_some_and(truthy));
                let mut rows: Vec<usize> = (0..n).collect();
                rows.sort_by(|&x, &y| {
                    let o = idx.iter().map(|&j| cmp(&self.cols[j][x], &self.cols[j][y])).find(|o| !o.is_eq()).unwrap_or(std::cmp::Ordering::Equal);
                    if desc { o.reverse() } else { o }
                });
                Ok(wrap(self.take(&rows)))
            }
            // groupBy(keys, { out: "agg" (column = out) | out: [column, "agg"] })
            "groupBy" => {
                let keys = names_arg(a.first());
                let kidx: Vec<usize> = keys.iter().map(|c| self.idx(c, "groupBy")).collect::<Result<_, _>>()?;
                let aggs: Vec<(String, usize, String)> = match a.get(1) {
                    Some(J::Object(m)) => {
                        let mut v: Vec<(String, J)> = m.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                        v.sort_by(|x, y| x.0.cmp(&y.0));
                        v.into_iter()
                            .map(|(out, spec)| -> Result<(String, usize, String), String> {
                                match spec {
                                    J::String(how) => Ok((out.clone(), self.idx(&out, "groupBy")?, how)),
                                    J::Array(l) => {
                                        let col = l.first().map(display).unwrap_or_default();
                                        let how = l.get(1).map(display).unwrap_or_else(|| "count".into());
                                        Ok((out, self.idx(&col, "groupBy")?, how))
                                    }
                                    _ => Err("groupBy: each aggregation is \"agg\" or [column, \"agg\"]".into()),
                                }
                            })
                            .collect::<Result<_, _>>()?
                    }
                    None | Some(J::Null) => Vec::new(),
                    Some(_) => return Err("groupBy(keys, { out: \"agg\" | [column, \"agg\"] })".into()),
                };
                let mut order: Vec<String> = Vec::new();
                let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
                for i in 0..n {
                    let k = kidx.iter().map(|&j| key(&self.cols[j][i])).collect::<Vec<_>>().join("\u{1}");
                    groups
                        .entry(k.clone())
                        .or_insert_with(|| {
                            order.push(k);
                            Vec::new()
                        })
                        .push(i);
                }
                let mut names = keys.clone();
                let mut cols: Vec<Vec<J>> = vec![Vec::new(); keys.len()];
                if aggs.is_empty() {
                    names.push("count".into());
                    cols.push(Vec::new());
                }
                for (out, _, _) in &aggs {
                    names.push(out.clone());
                    cols.push(Vec::new());
                }
                for k in &order {
                    let rows = &groups[k];
                    for (c, &j) in kidx.iter().enumerate() {
                        cols[c].push(self.cols[j][rows[0]].clone());
                    }
                    if aggs.is_empty() {
                        cols[keys.len()].push(J::from(rows.len()));
                    }
                    for (c, (_, j, how)) in aggs.iter().enumerate() {
                        let vals: Vec<J> = rows.iter().map(|&i| self.cols[*j][i].clone()).collect();
                        cols[keys.len() + c].push(aggregate(&vals, how, "groupBy")?);
                    }
                }
                Ok(wrap(Frame { names, cols }))
            }
            // join(other, on | [on], { how = "inner" | "left" | "right" | "outer", suffix = "_right" })
            "join" => {
                let other = frame_of(a.first().unwrap_or(&J::Null), "join")?;
                let on = names_arg(a.get(1));
                if on.is_empty() {
                    return Err("join(other, on, { how })".into());
                }
                let o = match a.get(2) {
                    Some(J::Object(m)) => m.clone(),
                    _ => serde_json::Map::new(),
                };
                let how = o.get("how").map(display).unwrap_or_else(|| "inner".into());
                if !["inner", "left", "right", "outer"].contains(&how.as_str()) {
                    return Err("join: 'how' must be inner, left, right or outer".into());
                }
                let suffix = o.get("suffix").map(display).unwrap_or_else(|| "_right".into());
                let li: Vec<usize> = on.iter().map(|c| self.idx(c, "join")).collect::<Result<_, _>>()?;
                let ri: Vec<usize> = on.iter().map(|c| other.idx(c, "join")).collect::<Result<_, _>>()?;
                let rkey = |i: usize| ri.iter().map(|&j| key(&other.cols[j][i])).collect::<Vec<_>>().join("\u{1}");
                let lkey = |i: usize| li.iter().map(|&j| key(&self.cols[j][i])).collect::<Vec<_>>().join("\u{1}");
                let mut index: HashMap<String, Vec<usize>> = HashMap::new();
                for i in 0..other.rows() {
                    index.entry(rkey(i)).or_default().push(i);
                }
                let rest: Vec<usize> = (0..other.names.len()).filter(|j| !ri.contains(j)).collect();
                let mut names = self.names.clone();
                for &j in &rest {
                    let nm = &other.names[j];
                    names.push(if self.names.contains(nm) { format!("{}{}", nm, suffix) } else { nm.clone() });
                }
                let mut pairs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
                let mut used = vec![false; other.rows()];
                for i in 0..n {
                    match index.get(&lkey(i)) {
                        Some(rs) => rs.iter().for_each(|&r| {
                            used[r] = true;
                            pairs.push((Some(i), Some(r)));
                        }),
                        None if how == "left" || how == "outer" => pairs.push((Some(i), None)),
                        None => {}
                    }
                }
                if how == "right" || how == "outer" {
                    if how == "right" {
                        pairs.retain(|p| p.1.is_some());
                    }
                    for (r, u) in used.iter().enumerate() {
                        if !u {
                            pairs.push((None, Some(r)));
                        }
                    }
                }
                let mut cols: Vec<Vec<J>> = vec![Vec::with_capacity(pairs.len()); names.len()];
                for (l, r) in &pairs {
                    for (j, c) in cols.iter_mut().enumerate().take(self.names.len()) {
                        c.push(match (l, li.iter().position(|&x| x == j), r) {
                            (Some(l), _, _) => self.cols[j][*l].clone(),
                            (None, Some(k), Some(r)) => other.cols[ri[k]][*r].clone(),
                            _ => J::Null,
                        });
                    }
                    for (k, &j) in rest.iter().enumerate() {
                        cols[self.names.len() + k].push(r.map_or(J::Null, |r| other.cols[j][r].clone()));
                    }
                }
                Ok(wrap(Frame { names, cols }))
            }
            "concat" => Ok(wrap(self.concat(&frame_of(a.first().unwrap_or(&J::Null), "concat")?))),
            "unique" => {
                let names = if a.is_empty() { self.names.clone() } else { names_arg(a.first()) };
                let idx: Vec<usize> = names.iter().map(|c| self.idx(c, "unique")).collect::<Result<_, _>>()?;
                let mut seen = std::collections::HashSet::new();
                let rows: Vec<usize> =
                    (0..n).filter(|&i| seen.insert(idx.iter().map(|&j| key(&self.cols[j][i])).collect::<Vec<_>>().join("\u{1}"))).collect();
                Ok(wrap(self.take(&rows)))
            }
            "dropNil" | "dropNa" => {
                let names = if a.is_empty() { self.names.clone() } else { names_arg(a.first()) };
                let idx: Vec<usize> = names.iter().map(|c| self.idx(c, method)).collect::<Result<_, _>>()?;
                let rows: Vec<usize> = (0..n).filter(|&i| idx.iter().all(|&j| !self.cols[j][i].is_null())).collect();
                Ok(wrap(self.take(&rows)))
            }
            // fillNil(value | { column: value })
            "fillNil" | "fillNa" => {
                let mut f = self.clone();
                for (j, c) in f.cols.iter_mut().enumerate() {
                    let fill = match a.first() {
                        Some(J::Object(m)) if crate::special_float(a.first().unwrap()).is_none() => m.get(&self.names[j]).cloned(),
                        Some(v) => Some(v.clone()),
                        None => None,
                    };
                    if let Some(v) = fill {
                        c.iter_mut().filter(|x| x.is_null()).for_each(|x| *x = v.clone());
                    }
                }
                Ok(wrap(f))
            }
            // sum/mean/min/max/count/median/std(column) → value
            "sum" | "mean" | "min" | "max" | "count" | "median" | "std" | "var" | "nunique" => {
                let j = self.idx(&str_arg(a, 0, method)?, method)?;
                aggregate(&self.cols[j], method, method)
            }
            "valueCounts" => {
                let j = self.idx(&str_arg(a, 0, "valueCounts")?, "valueCounts")?;
                let mut counts: Vec<(J, i64)> = Vec::new();
                let mut pos: HashMap<String, usize> = HashMap::new();
                for v in &self.cols[j] {
                    let k = key(v);
                    match pos.get(&k) {
                        Some(&p) => counts[p].1 += 1,
                        None => {
                            pos.insert(k, counts.len());
                            counts.push((v.clone(), 1));
                        }
                    }
                }
                counts.sort_by(|x, y| y.1.cmp(&x.1));
                let name = self.names[j].clone();
                Ok(wrap(Frame {
                    names: vec![name, "count".into()],
                    cols: vec![counts.iter().map(|c| c.0.clone()).collect(), counts.iter().map(|c| J::from(c.1)).collect()],
                }))
            }
            // describe() → count, mean, std, min, median, max of the numeric columns
            "describe" => {
                let numeric: Vec<usize> = (0..self.names.len()).filter(|&j| self.cols[j].iter().any(is_num)).collect();
                let stats = ["count", "mean", "std", "min", "median", "max"];
                let mut names = vec!["stat".to_string()];
                let mut cols = vec![stats.iter().map(|s| J::from(*s)).collect::<Vec<_>>()];
                for &j in &numeric {
                    names.push(self.names[j].clone());
                    cols.push(stats.iter().map(|s| aggregate(&self.cols[j], s, "describe").unwrap_or(J::Null)).collect());
                }
                Ok(wrap(Frame { names, cols }))
            }
            // sql(query, { other: frame }) — this frame is the table "df"
            "sql" => {
                let query = str_arg(a, 0, "sql")?;
                let mut tables = vec![("df".to_string(), self.clone())];
                if let Some(J::Object(m)) = a.get(1) {
                    for (k, v) in m.iter() {
                        tables.push((k.clone(), frame_of(v, "sql")?));
                    }
                }
                let send: Vec<Table> = tables
                    .iter()
                    .map(|(name, f)| (name.clone(), f.names.clone(), (0..f.rows()).map(|i| f.cols.iter().map(|c| to_cell(&c[i])).collect()).collect()))
                    .collect();
                let (names, rows) = run_sql(send, query)?;
                let mut cols = vec![Vec::with_capacity(rows.len()); names.len()];
                for r in rows {
                    for (j, c) in r.into_iter().enumerate() {
                        cols[j].push(match c {
                            Cell::Nil => J::Null,
                            Cell::Int(n) => J::from(n),
                            Cell::Real(f) => fnum(f),
                            Cell::Text(s) => J::String(s),
                        });
                    }
                }
                Ok(wrap(Frame { names, cols }))
            }
            other => Err(format!("method '{}' does not exist on DataFrame", other)),
        }
    }
}
