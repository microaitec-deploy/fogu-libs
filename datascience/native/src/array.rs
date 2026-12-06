//! Arrays (`datascience/array`): n-dimensional float64 arrays in the style of
//! NumPy — a port of the old `fogu:array` module onto JSON values.

use ndarray::{ArrayD, Axis, IxDyn};

use crate::{J, Obj, R, display_float, fnum, get, max_args, min_args, opt_arg, put, type_name, with_mut};

pub type A = ArrayD<f64>;

pub fn wrap(a: A) -> J {
    put(Obj::Array(a))
}

pub fn module(name: &str, a: &[J]) -> R {
    let need = |n: usize| min_args(a, n, &format!("np.{}", name));
    match name {
        "array" => {
            need(1)?;
            Ok(wrap(from_value(&a[0])?))
        }
        "zeros" => {
            need(1)?;
            Ok(wrap(A::zeros(IxDyn(&shape_arg(&a[0])?))))
        }
        "ones" => {
            need(1)?;
            Ok(wrap(A::ones(IxDyn(&shape_arg(&a[0])?))))
        }
        "full" => {
            need(2)?;
            Ok(wrap(A::from_elem(IxDyn(&shape_arg(&a[0])?), number(&a[1], "np.full")?)))
        }
        "eye" => {
            need(1)?;
            let n = number(&a[0], "np.eye")? as usize;
            let mut m = A::zeros(IxDyn(&[n, n]));
            for i in 0..n {
                m[[i, i].as_slice()] = 1.0;
            }
            Ok(wrap(m))
        }
        // arange(stop) · arange(start, stop, step = 1)
        "arange" => {
            need(1)?;
            let (start, stop, step) = match a.len() {
                1 => (0.0, number(&a[0], "np.arange")?, 1.0),
                2 => (number(&a[0], "np.arange")?, number(&a[1], "np.arange")?, 1.0),
                _ => (number(&a[0], "np.arange")?, number(&a[1], "np.arange")?, number(&a[2], "np.arange")?),
            };
            if step == 0.0 {
                return Err("np.arange: step must not be 0".into());
            }
            let n = ((stop - start) / step).ceil().max(0.0) as usize;
            Ok(wrap(A::from_shape_vec(IxDyn(&[n]), (0..n).map(|i| start + i as f64 * step).collect()).unwrap()))
        }
        "linspace" => {
            need(3)?;
            let (s, e2, n) = (number(&a[0], "np.linspace")?, number(&a[1], "np.linspace")?, number(&a[2], "np.linspace")? as usize);
            let v: Vec<f64> = (0..n).map(|i| if n == 1 { s } else { s + (e2 - s) * i as f64 / (n - 1) as f64 }).collect();
            Ok(wrap(A::from_shape_vec(IxDyn(&[n]), v).unwrap()))
        }
        "random" => {
            need(1)?;
            random(a, false)
        }
        "randn" => {
            need(1)?;
            random(a, true)
        }
        "concat" | "stack" => {
            need(1)?;
            let what = format!("np.{}", name);
            let arrs = arrays(&a[0], &what)?;
            let axis = opt_arg(a, 1).map(|v| number(v, &what)).transpose()?.unwrap_or(0.0) as usize;
            let views: Vec<_> = arrs.iter().map(|x| x.view()).collect();
            if name == "concat" {
                ndarray::concatenate(Axis(axis), &views).map(wrap).map_err(|e| format!("{}: {}", what, e))
            } else {
                ndarray::stack(Axis(axis), &views).map(wrap).map_err(|e| format!("{}: {}", what, e))
            }
        }
        // where(mask, a, b): elements of a where mask != 0, else of b
        "where" => {
            need(3)?;
            let mask = to_array(&a[0], "np.where")?;
            let x = broadcast_to(&to_array(&a[1], "np.where")?, mask.shape(), "np.where")?;
            let y = broadcast_to(&to_array(&a[2], "np.where")?, mask.shape(), "np.where")?;
            let mut out = mask.clone();
            ndarray::Zip::from(&mut out).and(&mask).and(&x).and(&y).for_each(|o, &m, &p, &q| *o = if m != 0.0 { p } else { q });
            Ok(wrap(out))
        }
        _ => Err(format!("np: unknown function '{}'", name)),
    }
}

/// A 2-D array (or a list of rows) as rows of floats — used by `ml`.
pub fn to_rows(v: &J) -> Option<Vec<Vec<f64>>> {
    let o = get(v)?;
    let Obj::Array(arr) = &*o else { return None };
    match arr.ndim() {
        2 => Some(arr.outer_iter().map(|r| r.iter().copied().collect()).collect()),
        1 => Some(arr.iter().map(|x| vec![*x]).collect()),
        _ => None,
    }
}

pub fn number(v: &J, what: &str) -> Result<f64, String> {
    crate::num(v).ok_or_else(|| format!("{}: expected a number, got '{}'", what, type_name(v)))
}

fn shape_arg(v: &J) -> Result<Vec<usize>, String> {
    let bad = || "np: a shape is an int or a list of ints >= 0".to_string();
    match v {
        J::Number(n) if crate::is_int(v) => n.as_u64().map(|n| vec![n as usize]).ok_or_else(bad),
        J::Array(l) => l.iter().map(|x| if crate::is_int(x) { x.as_u64().map(|n| n as usize).ok_or_else(bad) } else { Err(bad()) }).collect(),
        _ => Err(bad()),
    }
}

/// An array handle → its data.
fn as_array(v: &J) -> Option<A> {
    let o = get(v)?;
    match &*o {
        Obj::Array(a) => Some(a.clone()),
        _ => None,
    }
}

/// Nested lists → array (rectangular).
fn from_value(v: &J) -> Result<A, String> {
    if let Some(a) = as_array(v) {
        return Ok(a);
    }
    if crate::handle_id(v).is_some() {
        return Err(format!("np.array: expected a number, got '{}'", type_name(v)));
    }
    fn walk(v: &J, depth: usize, shape: &mut Vec<usize>, out: &mut Vec<f64>) -> Result<(), String> {
        match v {
            J::Array(l) => {
                if shape.len() == depth {
                    shape.push(l.len());
                } else if shape[depth] != l.len() {
                    return Err("np.array: the nested lists are not rectangular".into());
                }
                for x in l {
                    walk(x, depth + 1, shape, out)?;
                }
                Ok(())
            }
            x => {
                if depth != shape.len() {
                    return Err("np.array: the nested lists are not rectangular".into());
                }
                out.push(number(x, "np.array")?);
                Ok(())
            }
        }
    }
    let mut shape = Vec::new();
    let mut data = Vec::new();
    match v {
        J::Array(_) => walk(v, 0, &mut shape, &mut data)?,
        other => data.push(number(other, "np.array")?),
    }
    A::from_shape_vec(IxDyn(&shape), data).map_err(|e| format!("np.array: {}", e))
}

/// A number, a list or an array as an array.
fn to_array(v: &J, what: &str) -> Result<A, String> {
    match crate::num(v) {
        Some(x) if !v.is_array() => Ok(A::from_elem(IxDyn(&[]), x)),
        _ => from_value(v).map_err(|e| if crate::handle_id(v).is_some() { format!("{}: expected an Array, got '{}'", what, type_name(v)) } else { e }),
    }
}

fn arrays(v: &J, what: &str) -> Result<Vec<A>, String> {
    match v {
        J::Array(l) => l.iter().map(|x| to_array(x, what)).collect(),
        _ => Err(format!("{}: expects a list of arrays", what)),
    }
}

fn broadcast_to(a: &A, shape: &[usize], what: &str) -> Result<A, String> {
    a.broadcast(IxDyn(shape))
        .map(|v| v.to_owned())
        .ok_or_else(|| format!("{}: cannot broadcast shape {:?} to {:?}", what, a.shape(), shape))
}

/// Element-wise binary operation with NumPy broadcasting.
fn binary(a: &A, b: &A, what: &str, f: impl Fn(f64, f64) -> f64) -> Result<A, String> {
    let (na, nb) = (a.ndim(), b.ndim());
    let n = na.max(nb);
    let pad = |s: &[usize], k: usize| -> Vec<usize> { std::iter::repeat_n(1, n - k).chain(s.iter().copied()).collect() };
    let (sa, sb) = (pad(a.shape(), na), pad(b.shape(), nb));
    let mut shape = Vec::with_capacity(n);
    for (x, y) in sa.iter().zip(&sb) {
        shape.push(match (*x, *y) {
            (x, y) if x == y => x,
            (1, y) => y,
            (x, 1) => x,
            _ => return Err(format!("{}: shapes {:?} and {:?} cannot be broadcast together", what, a.shape(), b.shape())),
        });
    }
    let a2 = a.view().into_shape_with_order(IxDyn(&sa)).map_err(|e| e.to_string())?;
    let b2 = b.view().into_shape_with_order(IxDyn(&sb)).map_err(|e| e.to_string())?;
    let a3 = a2.broadcast(IxDyn(&shape)).unwrap();
    let b3 = b2.broadcast(IxDyn(&shape)).unwrap();
    let mut out = A::zeros(IxDyn(&shape));
    ndarray::Zip::from(&mut out).and(&a3).and(&b3).for_each(|o, &x, &y| *o = f(x, y));
    Ok(out)
}

fn random(a: &[J], normal: bool) -> R {
    let shape = shape_arg(&a[0])?;
    let mut seed = match opt_arg(a, 1) {
        Some(J::Object(m)) => m.get("seed").filter(|v| !v.is_null()).map(|v| number(v, "np.random")).transpose()?.map(|s| s as u64),
        _ => None,
    }
    .unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7));
    // splitmix64: spreads small seeds (1, 2, …) over the whole state
    seed = seed.wrapping_add(0x9E3779B97F4A7C15);
    seed = (seed ^ (seed >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    seed = (seed ^ (seed >> 27)).wrapping_mul(0x94D049BB133111EB);
    seed = (seed ^ (seed >> 31)).max(1);
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let n: usize = shape.iter().product();
    let data: Vec<f64> = (0..n)
        .map(|_| {
            if normal {
                // Box–Muller
                let (u1, u2) = (next().max(1e-300), next());
                (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
            } else {
                next()
            }
        })
        .collect();
    Ok(wrap(A::from_shape_vec(IxDyn(&shape), data).unwrap()))
}

/// Array → nested lists (integral values as ints).
fn to_value(a: &A) -> J {
    match a.ndim() {
        0 => crate::number_value(*a.iter().next().unwrap_or(&0.0)),
        1 => J::Array(a.iter().map(|x| crate::number_value(*x)).collect()),
        _ => J::Array(a.outer_iter().map(|r| to_value(&r.to_owned())).collect()),
    }
}

pub fn display(a: &A) -> String {
    fn go(a: &A) -> String {
        match a.ndim() {
            0 => display_float(*a.iter().next().unwrap_or(&0.0)),
            1 => format!("[{}]", a.iter().map(|x| display_float(*x)).collect::<Vec<_>>().join(", ")),
            _ => format!("[{}]", a.outer_iter().map(|r| go(&r.to_owned())).collect::<Vec<_>>().join(", ")),
        }
    }
    format!("array({})", go(a))
}

/// Gauss–Jordan inverse (None when singular).
fn inverse(m: &A) -> Option<A> {
    let n = m.shape()[0];
    let mut a: Vec<Vec<f64>> = m.outer_iter().map(|r| r.iter().copied().collect()).collect();
    let mut inv: Vec<Vec<f64>> = (0..n).map(|i| (0..n).map(|j| if i == j { 1.0 } else { 0.0 }).collect()).collect();
    for c in 0..n {
        let p = (c..n).max_by(|&x, &y| a[x][c].abs().partial_cmp(&a[y][c].abs()).unwrap())?;
        if a[p][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, p);
        inv.swap(c, p);
        let d = a[c][c];
        for j in 0..n {
            a[c][j] /= d;
            inv[c][j] /= d;
        }
        for r in 0..n {
            if r != c {
                let f = a[r][c];
                for j in 0..n {
                    a[r][j] -= f * a[c][j];
                    inv[r][j] -= f * inv[c][j];
                }
            }
        }
    }
    A::from_shape_vec(IxDyn(&[n, n]), inv.into_iter().flatten().collect()).ok()
}

fn det(m: &A) -> f64 {
    let n = m.shape()[0];
    let mut a: Vec<Vec<f64>> = m.outer_iter().map(|r| r.iter().copied().collect()).collect();
    let mut d = 1.0;
    for c in 0..n {
        let Some(p) = (c..n).max_by(|&x, &y| a[x][c].abs().partial_cmp(&a[y][c].abs()).unwrap()) else { return 0.0 };
        if a[p][c].abs() < 1e-12 {
            return 0.0;
        }
        if p != c {
            a.swap(c, p);
            d = -d;
        }
        d *= a[c][c];
        for r in c + 1..n {
            let f = a[r][c] / a[c][c];
            for j in c..n {
                a[r][j] -= f * a[c][j];
            }
        }
    }
    d
}

fn axis_arg(arr: &A, a: &[J], method: &str) -> Result<Option<usize>, String> {
    match opt_arg(a, 0) {
        None => Ok(None),
        Some(v) => {
            let ax = number(v, method)?;
            let ax = if ax < 0.0 { arr.ndim() as f64 + ax } else { ax };
            if ax < 0.0 || ax as usize >= arr.ndim() {
                return Err(format!("{}: axis {} is out of range for {} dimensions", method, number(v, method)?, arr.ndim()));
            }
            Ok(Some(ax as usize))
        }
    }
}

fn index(arr: &A, a: &[J], method: &str) -> Result<Vec<usize>, String> {
    a.iter()
        .enumerate()
        .map(|(d, v)| {
            let i = number(v, method)? as i64;
            let len = *arr.shape().get(d).ok_or_else(|| format!("{}: too many indexes for a {}-D array", method, arr.ndim()))? as i64;
            let i = if i < 0 { len + i } else { i };
            if i < 0 || i >= len {
                return Err(format!("{}: index {} is out of range for axis {} (size {})", method, number(v, method)?, d, len));
            }
            Ok(i as usize)
        })
        .collect()
}

fn reduce(arr: &A, a: &[J], method: &str) -> R {
    let axis = axis_arg(arr, a, method)?;
    if arr.is_empty() {
        return Err(format!("{}: the array is empty", method));
    }
    let f = |v: ndarray::ArrayViewD<f64>| -> f64 {
        let n = v.len() as f64;
        match method {
            "sum" => v.sum(),
            "prod" => v.product(),
            "mean" => v.sum() / n,
            "min" => v.fold(f64::INFINITY, |m, &x| m.min(x)),
            "max" => v.fold(f64::NEG_INFINITY, |m, &x| m.max(x)),
            "var" | "std" => {
                let mean = v.sum() / n;
                let var = v.fold(0.0, |s, &x| s + (x - mean).powi(2)) / n;
                if method == "std" { var.sqrt() } else { var }
            }
            "argmin" => v.iter().enumerate().fold((0, f64::INFINITY), |(bi, bv), (i, &x)| if x < bv { (i, x) } else { (bi, bv) }).0 as f64,
            "argmax" => v.iter().enumerate().fold((0, f64::NEG_INFINITY), |(bi, bv), (i, &x)| if x > bv { (i, x) } else { (bi, bv) }).0 as f64,
            _ => unreachable!(),
        }
    };
    Ok(match axis {
        None => {
            let r = f(arr.view());
            if method.starts_with("arg") { J::from(r as i64) } else { fnum(r) }
        }
        Some(ax) => {
            let mut shape = arr.shape().to_vec();
            shape.remove(ax);
            let vals: Vec<f64> = arr.lanes(Axis(ax)).into_iter().map(|l| f(l.into_dyn())).collect();
            wrap(A::from_shape_vec(IxDyn(&shape), vals).map_err(|e| e.to_string())?)
        }
    })
}

fn shape_list_signed(v: &J) -> Result<Vec<i64>, String> {
    match v {
        J::Array(l) => l
            .iter()
            .map(|x| match x.as_i64() {
                Some(n) if crate::is_int(x) && n >= -1 => Ok(n),
                _ => Err("reshape: a shape is a list of ints (one may be -1)".to_string()),
            })
            .collect(),
        _ => Err("reshape: a shape is a list of ints".into()),
    }
}

/// `array.<method>(this, args…)`.
pub fn method(this: &J, method: &str, a: &[J]) -> R {
    if method == "set" {
        // set(i, j, …, value) — in place
        let (val, idx) = a.split_last().ok_or("set(indexes..., value)")?;
        let v = number(val, "set")?;
        return with_mut(this, |o| {
            let Obj::Array(arr) = o else { return Err(format!("set: expected an Array, got '{}'", type_name(this))) };
            let idx = index(arr, idx, "set")?;
            if idx.len() != arr.ndim() {
                return Err(format!("set: needs {} indexes", arr.ndim()));
            }
            arr[idx.as_slice()] = v;
            Ok(J::Null)
        })
        .unwrap_or_else(|| Err("set: the array was released".into()));
    }
    let obj = get(this).ok_or_else(|| format!("{}: the array was released (or is not an array)", method))?;
    let Obj::Array(arr) = &*obj else { return Err(format!("{}: expected an Array, got '{}'", method, type_name(this))) };
    let unary = |f: fn(f64) -> f64| Ok(wrap(arr.mapv(f)));
    match method {
        "toList" => Ok(to_value(arr)),
        "toString" => Ok(J::from(display(arr))),
        "copy" => Ok(wrap(arr.clone())),
        "reshape" => {
            let mut shape: Vec<i64> = match a {
                [J::Array(_)] => shape_list_signed(&a[0])?,
                _ => a.iter().map(|v| number(v, "reshape").map(|x| x as i64)).collect::<Result<_, _>>()?,
            };
            // one -1 is inferred
            if let Some(p) = shape.iter().position(|&d| d == -1) {
                let known: i64 = shape.iter().filter(|&&d| d != -1).product();
                shape[p] = if known == 0 { 0 } else { arr.len() as i64 / known };
            }
            let shape: Vec<usize> = shape.into_iter().map(|d| d.max(0) as usize).collect();
            arr.clone()
                .into_shape_with_order(IxDyn(&shape))
                .map(wrap)
                .map_err(|_| format!("reshape: cannot reshape {} elements into {:?}", arr.len(), shape))
        }
        "flatten" => Ok(wrap(A::from_shape_vec(IxDyn(&[arr.len()]), arr.iter().copied().collect()).unwrap())),
        "transpose" | "T" => Ok(wrap(arr.t().to_owned())),
        // get(i, j, …) → a number (all indexes) or a sub-array
        "get" => {
            let idx = index(arr, a, "get")?;
            if idx.len() == arr.ndim() {
                return Ok(fnum(arr[idx.as_slice()]));
            }
            let mut v = arr.view();
            for i in idx {
                v = v.index_axis_move(Axis(0), i);
            }
            Ok(wrap(v.to_owned()))
        }
        "row" | "col" => {
            if arr.ndim() != 2 {
                return Err(format!("{}: needs a 2-D array", method));
            }
            let ax = if method == "row" { 0 } else { 1 };
            let i = number(a.first().unwrap_or(&J::Null), method)? as usize;
            if i >= arr.shape()[ax] {
                return Err(format!("{}: index {} is out of range", method, i));
            }
            Ok(wrap(arr.index_axis(Axis(ax), i).to_owned()))
        }
        // slice(start, end, axis = 0)
        "slice" => {
            let n = |i: usize| a.get(i).map(|v| number(v, "slice")).transpose();
            let ax = n(2)?.unwrap_or(0.0) as usize;
            if ax >= arr.ndim() {
                return Err("slice: axis out of range".into());
            }
            let len = arr.shape()[ax] as i64;
            let fix = |x: f64| -> usize {
                let x = x as i64;
                (if x < 0 { len + x } else { x }).clamp(0, len) as usize
            };
            let s = fix(n(0)?.unwrap_or(0.0));
            let e = fix(n(1)?.unwrap_or(len as f64));
            Ok(wrap(arr.slice_axis(Axis(ax), ndarray::Slice::from(s..e.max(s))).to_owned()))
        }
        "add" | "sub" | "mul" | "div" | "pow" | "mod" | "maximum" | "minimum" | "gt" | "ge" | "lt" | "le" | "eq" | "ne" => {
            max_args(a, 1, method)?;
            let other = to_array(a.first().ok_or(format!("{}(x)", method))?, method)?;
            let f: fn(f64, f64) -> f64 = match method {
                "add" => |x, y| x + y,
                "sub" => |x, y| x - y,
                "mul" => |x, y| x * y,
                "div" => |x, y| x / y,
                "pow" => f64::powf,
                "mod" => |x, y| x.rem_euclid(y),
                "maximum" => f64::max,
                "minimum" => f64::min,
                "gt" => |x, y| (x > y) as i32 as f64,
                "ge" => |x, y| (x >= y) as i32 as f64,
                "lt" => |x, y| (x < y) as i32 as f64,
                "le" => |x, y| (x <= y) as i32 as f64,
                "eq" => |x, y| (x == y) as i32 as f64,
                _ => |x, y| (x != y) as i32 as f64,
            };
            Ok(wrap(binary(arr, &other, method, f)?))
        }
        "dot" | "matmul" => {
            let b = to_array(a.first().ok_or("dot(other)")?, method)?;
            let r = match (arr.ndim(), b.ndim()) {
                (1, 1) if arr.len() == b.len() => A::from_elem(IxDyn(&[]), arr.iter().zip(b.iter()).map(|(x, y)| x * y).sum()),
                (2, 1) | (2, 2) | (1, 2) => {
                    let m = if arr.ndim() == 1 { arr.clone().into_shape_with_order(IxDyn(&[1, arr.len()])).unwrap() } else { arr.clone() };
                    let bv = if b.ndim() == 1 { b.clone().into_shape_with_order(IxDyn(&[b.len(), 1])).unwrap() } else { b.clone() };
                    let m2 = m.into_dimensionality::<ndarray::Ix2>().unwrap();
                    let b2 = bv.into_dimensionality::<ndarray::Ix2>().unwrap();
                    if m2.ncols() != b2.nrows() {
                        return Err(format!("{}: shapes {:?} and {:?} are not aligned", method, arr.shape(), b.shape()));
                    }
                    let p = m2.dot(&b2).into_dyn();
                    match (arr.ndim(), b.ndim()) {
                        (2, 1) => p.into_shape_with_order(IxDyn(&[arr.shape()[0]])).unwrap(),
                        (1, 2) => p.into_shape_with_order(IxDyn(&[b.shape()[1]])).unwrap(),
                        _ => p,
                    }
                }
                _ => return Err(format!("{}: shapes {:?} and {:?} are not aligned", method, arr.shape(), b.shape())),
            };
            Ok(if r.ndim() == 0 { fnum(r.iter().next().copied().unwrap_or(0.0)) } else { wrap(r) })
        }
        "sum" | "prod" | "mean" | "min" | "max" | "var" | "std" | "argmin" | "argmax" => reduce(arr, a, method),
        "cumsum" => {
            let mut acc = 0.0;
            Ok(wrap(
                A::from_shape_vec(
                    IxDyn(&[arr.len()]),
                    arr.iter()
                        .map(|x| {
                            acc += x;
                            acc
                        })
                        .collect(),
                )
                .unwrap(),
            ))
        }
        "sqrt" => unary(f64::sqrt),
        "exp" => unary(f64::exp),
        "log" => unary(f64::ln),
        "abs" => unary(f64::abs),
        "sin" => unary(f64::sin),
        "cos" => unary(f64::cos),
        "tanh" => unary(f64::tanh),
        "floor" => unary(f64::floor),
        "ceil" => unary(f64::ceil),
        "neg" => unary(|x| -x),
        "sigmoid" => unary(|x| 1.0 / (1.0 + (-x).exp())),
        "round" => {
            let d = opt_arg(a, 0).map(|v| number(v, "round")).transpose()?.unwrap_or(0.0) as i32;
            let p = 10f64.powi(d);
            Ok(wrap(arr.mapv(|x| (x * p).round() / p)))
        }
        "clip" => {
            let lo = number(a.first().ok_or("clip(min, max)")?, "clip")?;
            let hi = number(a.get(1).ok_or("clip(min, max)")?, "clip")?;
            Ok(wrap(arr.mapv(|x| x.clamp(lo, hi))))
        }
        "sort" | "unique" => {
            let mut v: Vec<f64> = arr.iter().copied().collect();
            v.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
            if method == "unique" {
                v.dedup();
            }
            Ok(wrap(A::from_shape_vec(IxDyn(&[v.len()]), v).unwrap()))
        }
        "inv" | "det" => {
            if arr.ndim() != 2 || arr.shape()[0] != arr.shape()[1] {
                return Err(format!("{}: needs a square 2-D array", method));
            }
            if method == "det" {
                return Ok(fnum(det(arr)));
            }
            inverse(arr).map(wrap).ok_or_else(|| io_err!("inv: the matrix is singular"))
        }
        "norm" => Ok(fnum(arr.iter().map(|x| x * x).sum::<f64>().sqrt())),
        other => Err(format!("method '{}' does not exist on Array", other)),
    }
}
