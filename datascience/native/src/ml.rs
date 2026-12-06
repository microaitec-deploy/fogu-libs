//! Machine learning (`datascience/ml`) with smartcore — a port of the old
//! `fogu:ml` module onto JSON values. Saved model files use the same format,
//! so models saved by `fogu:ml` load here and the other way round.

use serde::{Deserialize, Serialize};
use smartcore::cluster::kmeans::{KMeans, KMeansParameters};
use smartcore::ensemble::random_forest_classifier::{RandomForestClassifier, RandomForestClassifierParameters};
use smartcore::ensemble::random_forest_regressor::{RandomForestRegressor, RandomForestRegressorParameters};
use smartcore::linalg::basic::matrix::DenseMatrix;
use smartcore::linear::linear_regression::LinearRegression;
use smartcore::linear::logistic_regression::LogisticRegression;
use smartcore::linear::ridge_regression::{RidgeRegression, RidgeRegressionParameters};
use smartcore::metrics::distance::euclidian::Euclidian;
use smartcore::naive_bayes::gaussian::GaussianNB;
use smartcore::neighbors::knn_classifier::{KNNClassifier, KNNClassifierParameters};
use smartcore::svm::Kernels;
use smartcore::svm::svc::{SVC, SVCParameters};
use smartcore::tree::decision_tree_classifier::{DecisionTreeClassifier, DecisionTreeClassifierParameters};

use crate::{J, Obj, R, display, fnum, get, key, max_args, min_args, opt_arg, put, str_arg, truthy, type_name};

type M = DenseMatrix<f64>;
type Opts = serde_json::Map<String, J>;

#[derive(Serialize, Deserialize)]
pub enum Inner {
    Logistic(LogisticRegression<f64, u32, M, Vec<u32>>),
    Knn(KNNClassifier<f64, u32, M, Vec<u32>, Euclidian<f64>>),
    Tree(DecisionTreeClassifier<f64, u32, M, Vec<u32>>),
    Forest(RandomForestClassifier<f64, u32, M, Vec<u32>>),
    NaiveBayes(GaussianNB<f64, u32, M, Vec<u32>>),
    /// SVC is binary: classes 0/1 as -1/+1
    Svm(Vec<Vec<f64>>, Vec<i32>, f64, String, f64),
    Linear(LinearRegression<f64, f64, M, Vec<f64>>),
    Ridge(RidgeRegression<f64, f64, M, Vec<f64>>),
    ForestRegressor(RandomForestRegressor<f64, f64, M, Vec<f64>>),
    KMeans(KMeans<f64, u32, M, Vec<u32>>),
}

#[derive(Serialize, Deserialize)]
pub struct Saved {
    pub kind: String,
    /// class labels as JSON (index = encoded class)
    pub labels: Vec<J>,
    pub features: usize,
    pub inner: Inner,
}

pub struct Scaler {
    minmax: bool,
    pub mean: Vec<f64>,
    pub std: Vec<f64>,
    pub min: Vec<f64>,
    pub max: Vec<f64>,
}

pub const CLASSIFIERS: &[&str] = &["logistic", "knn", "tree", "forest", "naiveBayes", "svm"];
pub const REGRESSORS: &[&str] = &["linear", "ridge", "forestRegressor"];

pub fn module(name: &str, a: &[J]) -> R {
    match name {
        // ml.train(kind, X, y, options) → Model  (kmeans: ml.train("kmeans", X, nil, { k }))
        "train" => {
            min_args(a, 2, "ml.train")?;
            max_args(a, 4, "ml.train")?;
            let kind = str_arg(a, 0, "ml.train")?;
            let x = matrix(&a[1], "ml.train")?;
            let o = opts(opt_arg(a, 3))?;
            let saved = train(&kind, &x, opt_arg(a, 2), &o)?;
            Ok(put(Obj::Model(Box::new(saved))))
        }
        "load" => {
            min_args(a, 1, "ml.load")?;
            max_args(a, 1, "ml.load")?;
            let path = str_arg(a, 0, "ml.load")?;
            let text = std::fs::read_to_string(&path).map_err(|e| io_err!("ml.load: {}: {}", path, e))?;
            let m: Saved = serde_json::from_str(&text).map_err(|e| io_err!("ml.load: {}: not a fogu:ml model ({})", path, e))?;
            Ok(put(Obj::Model(Box::new(m))))
        }
        // ml.split(X, y, { test = 0.25, seed, shuffle = true }) → { xTrain, xTest, yTrain, yTest }
        "split" => {
            min_args(a, 2, "ml.split")?;
            max_args(a, 3, "ml.split")?;
            let rows = rows_of(&a[0], "ml.split")?;
            let ys = match &a[1] {
                J::Array(l) => l.clone(),
                J::Null => vec![J::Null; rows.len()],
                other => return Err(format!("ml.split: y must be a list, got '{}'", type_name(other))),
            };
            if ys.len() != rows.len() {
                return Err(format!("ml.split: X has {} rows but y has {}", rows.len(), ys.len()));
            }
            let o = opts(opt_arg(a, 2))?;
            let test = num(o.get("test"), 0.25);
            let mut idx: Vec<usize> = (0..rows.len()).collect();
            if o.get("shuffle").is_none_or(truthy) {
                let mut rng = Rng(o.get("seed").filter(|v| !v.is_null()).map(|v| num(Some(v), 0.0) as u64).unwrap_or_else(seed_now));
                for i in (1..idx.len()).rev() {
                    idx.swap(i, (rng.next() % (i as u64 + 1)) as usize);
                }
            }
            let n_test = ((rows.len() as f64) * test).round() as usize;
            let (te, tr) = idx.split_at(n_test.min(rows.len()));
            let pick = |ids: &[usize], src: &[J]| J::Array(ids.iter().map(|&i| src[i].clone()).collect());
            let mut m = serde_json::Map::new();
            m.insert("xTrain".into(), pick(tr, &rows));
            m.insert("xTest".into(), pick(te, &rows));
            m.insert("yTrain".into(), pick(tr, &ys));
            m.insert("yTest".into(), pick(te, &ys));
            Ok(J::Object(m))
        }
        "accuracy" => {
            let (t, p) = pairs(a, "ml.accuracy")?;
            let ok = t.iter().zip(&p).filter(|(x, y)| x == y).count();
            Ok(fnum(if t.is_empty() { 0.0 } else { ok as f64 / t.len() as f64 }))
        }
        // ml.confusion(yTrue, yPred) → { labels, matrix } (rows: true, columns: predicted)
        "confusion" => {
            let (t, p) = pairs(a, "ml.confusion")?;
            let mut labels: Vec<String> = t.iter().chain(&p).cloned().collect();
            labels.sort();
            labels.dedup();
            let pos = |s: &String| labels.iter().position(|l| l == s).unwrap();
            let mut m = vec![vec![0i64; labels.len()]; labels.len()];
            for (x, y) in t.iter().zip(&p) {
                m[pos(x)][pos(y)] += 1;
            }
            let mut out = serde_json::Map::new();
            out.insert("labels".into(), J::from(labels.clone()));
            out.insert("matrix".into(), J::from(m));
            Ok(J::Object(out))
        }
        // ml.report(yTrue, yPred) → { label: { precision, recall, f1, support } }
        "report" => {
            let (t, p) = pairs(a, "ml.report")?;
            let mut labels: Vec<String> = t.clone();
            labels.sort();
            labels.dedup();
            let mut out = serde_json::Map::new();
            for l in &labels {
                let tp = t.iter().zip(&p).filter(|(x, y)| *x == l && *y == l).count() as f64;
                let fp = t.iter().zip(&p).filter(|(x, y)| *x != l && *y == l).count() as f64;
                let fneg = t.iter().zip(&p).filter(|(x, y)| *x == l && *y != l).count() as f64;
                let prec = if tp + fp == 0.0 { 0.0 } else { tp / (tp + fp) };
                let rec = if tp + fneg == 0.0 { 0.0 } else { tp / (tp + fneg) };
                let f1 = if prec + rec == 0.0 { 0.0 } else { 2.0 * prec * rec / (prec + rec) };
                let mut m = serde_json::Map::new();
                m.insert("precision".into(), fnum(round4(prec)));
                m.insert("recall".into(), fnum(round4(rec)));
                m.insert("f1".into(), fnum(round4(f1)));
                m.insert("support".into(), J::from((tp + fneg) as i64));
                out.insert(l.clone(), J::Object(m));
            }
            Ok(J::Object(out))
        }
        "mse" => {
            let (t, p) = num_pairs(a, "ml.mse")?;
            Ok(fnum(t.iter().zip(&p).map(|(x, y)| (x - y).powi(2)).sum::<f64>() / t.len().max(1) as f64))
        }
        "mae" => {
            let (t, p) = num_pairs(a, "ml.mae")?;
            Ok(fnum(t.iter().zip(&p).map(|(x, y)| (x - y).abs()).sum::<f64>() / t.len().max(1) as f64))
        }
        "r2" => {
            let (t, p) = num_pairs(a, "ml.r2")?;
            Ok(fnum(r2(&t, &p)))
        }
        // ml.scaler(X, { method = "standard" | "minmax" }) → Scaler
        "scaler" => {
            min_args(a, 1, "ml.scaler")?;
            max_args(a, 2, "ml.scaler")?;
            let x = matrix(&a[0], "ml.scaler")?;
            let o = opts(opt_arg(a, 1))?;
            let method = o.get("method").map(display).unwrap_or_else(|| "standard".into());
            if method != "standard" && method != "minmax" {
                return Err("ml.scaler: 'method' must be \"standard\" or \"minmax\"".into());
            }
            let cols = x.first().map_or(0, Vec::len);
            let col = |j: usize| x.iter().map(move |r| r[j]);
            let n = x.len().max(1) as f64;
            let mean: Vec<f64> = (0..cols).map(|j| col(j).sum::<f64>() / n).collect();
            let std: Vec<f64> = (0..cols).map(|j| (col(j).map(|v| (v - mean[j]).powi(2)).sum::<f64>() / n).sqrt()).collect();
            let min: Vec<f64> = (0..cols).map(|j| col(j).fold(f64::INFINITY, f64::min)).collect();
            let max: Vec<f64> = (0..cols).map(|j| col(j).fold(f64::NEG_INFINITY, f64::max)).collect();
            Ok(put(Obj::Scaler(Scaler { minmax: method == "minmax", mean, std, min, max })))
        }
        "models" => Ok(J::from(CLASSIFIERS.iter().chain(REGRESSORS).chain(&["kmeans"]).map(|s| s.to_string()).collect::<Vec<_>>())),
        _ => Err(format!("ml: unknown function '{}'", name)),
    }
}

fn round4(f: f64) -> f64 {
    (f * 10000.0).round() / 10000.0
}

fn seed_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(42)
}

/// xorshift64* — small, deterministic for a seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        if self.0 < 1 << 32 {
            // spread small seeds (splitmix64)
            let mut z = self.0.wrapping_add(0x9E3779B97F4A7C15);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            self.0 = (z ^ (z >> 31)) | (1 << 40);
        }
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
}

fn opts(v: Option<&J>) -> Result<Opts, String> {
    match v {
        None => Ok(Opts::new()),
        Some(J::Object(m)) => Ok(m.clone()),
        Some(other) => Err(format!("ml: options must be a map, got '{}'", type_name(other))),
    }
}

/// A number option (ints and floats only, like the old module).
fn num(v: Option<&J>, d: f64) -> f64 {
    match v {
        Some(x @ J::Number(_)) => x.as_f64().unwrap_or(d),
        Some(x) => crate::special_float(x).unwrap_or(d),
        _ => d,
    }
}

fn rows_of(v: &J, what: &str) -> Result<Vec<J>, String> {
    match v {
        J::Array(l) => Ok(l.clone()),
        J::Object(_) if crate::handle_id(v).is_some() => match crate::array::to_rows(v) {
            Some(r) => Ok(r.into_iter().map(|row| J::Array(row.into_iter().map(fnum).collect())).collect()),
            None => Err(format!("{}: X must be a list of rows or a 2-D array", what)),
        },
        other => Err(format!("{}: X must be a list of rows, got '{}'", what, type_name(other))),
    }
}

/// X as rows of floats (all the same length).
fn matrix(v: &J, what: &str) -> Result<Vec<Vec<f64>>, String> {
    if let Some(r) = crate::array::to_rows(v) {
        return Ok(r);
    }
    let rows = rows_of(v, what)?;
    let mut out: Vec<Vec<f64>> = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        let row: Vec<f64> = match r {
            J::Array(l) => l
                .iter()
                .map(|x| match x {
                    J::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
                    J::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
                    other => crate::special_float(other).ok_or_else(|| io_err!("{}: row {} has a non-numeric value '{}'", what, i, display(other))),
                })
                .collect::<Result<_, _>>()?,
            J::Number(n) => vec![n.as_f64().unwrap_or(0.0)],
            other => return Err(format!("{}: row {} must be a list of numbers, got '{}'", what, i, type_name(other))),
        };
        if let Some(first) = out.first() {
            if first.len() != row.len() {
                return Err(io_err!("{}: row {} has {} features, row 0 has {}", what, i, row.len(), first.len()));
            }
        }
        out.push(row);
    }
    if out.is_empty() {
        return Err(io_err!("{}: X is empty", what));
    }
    Ok(out)
}

fn dense(x: &[Vec<f64>]) -> Result<M, String> {
    DenseMatrix::from_2d_vec(&x.to_vec()).map_err(|e| io_err!("ml: {}", e))
}

/// Labels as plain text: strings without quotes, other values as JSON.
fn pairs(a: &[J], what: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let get = |i: usize| match a.get(i) {
        Some(J::Array(l)) => Ok(l.iter().map(|v| match v {
            J::String(s) => s.clone(),
            other => key(other),
        }).collect::<Vec<_>>()),
        _ => Err(format!("{}: expects two lists (true and predicted)", what)),
    };
    let (t, p) = (get(0)?, get(1)?);
    if t.len() != p.len() {
        return Err(format!("{}: the lists have different lengths ({} and {})", what, t.len(), p.len()));
    }
    Ok((t, p))
}

fn num_pairs(a: &[J], what: &str) -> Result<(Vec<f64>, Vec<f64>), String> {
    let get = |i: usize| -> Result<Vec<f64>, String> {
        match a.get(i) {
            Some(J::Array(l)) => l
                .iter()
                .map(|x| match x {
                    J::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
                    other => crate::special_float(other).ok_or_else(|| format!("{}: expects lists of numbers", what)),
                })
                .collect(),
            _ => Err(format!("{}: expects two lists of numbers", what)),
        }
    };
    let (t, p) = (get(0)?, get(1)?);
    if t.len() != p.len() {
        return Err(format!("{}: the lists have different lengths", what));
    }
    Ok((t, p))
}

fn r2(t: &[f64], p: &[f64]) -> f64 {
    let mean = t.iter().sum::<f64>() / t.len().max(1) as f64;
    let ss_tot: f64 = t.iter().map(|y| (y - mean).powi(2)).sum();
    let ss_res: f64 = t.iter().zip(p).map(|(y, f)| (y - f).powi(2)).sum();
    if ss_tot == 0.0 { 0.0 } else { 1.0 - ss_res / ss_tot }
}

fn fail(e: smartcore::error::Failed) -> String {
    io_err!("ml: {}", e)
}

fn train(kind: &str, x: &[Vec<f64>], y: Option<&J>, o: &Opts) -> Result<Saved, String> {
    let xm = dense(x)?;
    let features = x[0].len();
    let seed = o.get("seed").map(|v| num(Some(v), 0.0) as u64);
    let ys: Vec<J> = match y {
        Some(J::Array(l)) => l.clone(),
        None if kind == "kmeans" => Vec::new(),
        Some(other) => return Err(format!("ml.train: y must be a list, got '{}'", type_name(other))),
        None => return Err(format!("ml.train: '{}' needs the targets y", kind)),
    };
    if kind != "kmeans" && ys.len() != x.len() {
        return Err(io_err!("ml.train: X has {} rows but y has {}", x.len(), ys.len()));
    }
    if CLASSIFIERS.contains(&kind) {
        // encode the labels: first appearance order
        let mut labels: Vec<String> = Vec::new();
        let mut json_labels = Vec::new();
        let yc: Vec<u32> = ys
            .iter()
            .map(|v| {
                let k = key(v);
                match labels.iter().position(|l| *l == k) {
                    Some(i) => i as u32,
                    None => {
                        labels.push(k);
                        json_labels.push(v.clone());
                        (labels.len() - 1) as u32
                    }
                }
            })
            .collect();
        if labels.len() < 2 {
            return Err(io_err!("ml.train: classification needs at least two classes in y"));
        }
        let k_neighbors = num(o.get("k"), 3.0) as usize;
        let depth = o.get("maxDepth").map(|v| num(Some(v), 0.0) as u16);
        let inner = match kind {
            "logistic" => Inner::Logistic(LogisticRegression::fit(&xm, &yc, Default::default()).map_err(fail)?),
            "knn" => Inner::Knn(KNNClassifier::fit(&xm, &yc, KNNClassifierParameters::default().with_k(k_neighbors)).map_err(fail)?),
            "tree" => {
                let mut p = DecisionTreeClassifierParameters::default();
                if let Some(d) = depth {
                    p = p.with_max_depth(d);
                }
                if let Some(s) = seed {
                    p.seed = Some(s);
                }
                Inner::Tree(DecisionTreeClassifier::fit(&xm, &yc, p).map_err(fail)?)
            }
            "forest" => {
                let mut p = RandomForestClassifierParameters::default().with_n_trees(num(o.get("trees"), 100.0) as u16);
                if let Some(d) = depth {
                    p = p.with_max_depth(d);
                }
                if let Some(s) = seed {
                    p = p.with_seed(s);
                }
                Inner::Forest(RandomForestClassifier::fit(&xm, &yc, p).map_err(fail)?)
            }
            "naiveBayes" => Inner::NaiveBayes(GaussianNB::fit(&xm, &yc, Default::default()).map_err(fail)?),
            "svm" => {
                if labels.len() != 2 {
                    return Err(io_err!("ml.train: 'svm' is a binary classifier (exactly two classes)"));
                }
                let c = num(o.get("c"), 1.0);
                let kernel = o.get("kernel").map(display).unwrap_or_else(|| "linear".into());
                let gamma = num(o.get("gamma"), 1.0 / features as f64);
                let ys: Vec<i32> = yc.iter().map(|&c| if c == 0 { -1 } else { 1 }).collect();
                // validate now (the model keeps the data and is refit lazily on predict)
                svc_predict(x, &ys, c, &kernel, gamma, &x[..1])?;
                Inner::Svm(x.to_vec(), ys, c, kernel, gamma)
            }
            _ => unreachable!(),
        };
        return Ok(Saved { kind: kind.into(), labels: json_labels, features, inner });
    }
    if REGRESSORS.contains(&kind) {
        let yr: Vec<f64> = ys
            .iter()
            .map(|v| match v {
                J::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
                other => crate::special_float(other).ok_or_else(|| io_err!("ml.train: regression targets must be numbers, got '{}'", display(other))),
            })
            .collect::<Result<_, _>>()?;
        let inner = match kind {
            "linear" => Inner::Linear(LinearRegression::fit(&xm, &yr, Default::default()).map_err(fail)?),
            "ridge" => Inner::Ridge(RidgeRegression::fit(&xm, &yr, RidgeRegressionParameters::default().with_alpha(num(o.get("alpha"), 1.0))).map_err(fail)?),
            _ => {
                let mut p = RandomForestRegressorParameters::default().with_n_trees(num(o.get("trees"), 100.0) as usize);
                if let Some(d) = o.get("maxDepth") {
                    p = p.with_max_depth(num(Some(d), 0.0) as u16);
                }
                if let Some(s) = seed {
                    p = p.with_seed(s);
                }
                Inner::ForestRegressor(RandomForestRegressor::fit(&xm, &yr, p).map_err(fail)?)
            }
        };
        return Ok(Saved { kind: kind.into(), labels: Vec::new(), features, inner });
    }
    if kind == "kmeans" {
        let k = num(o.get("k"), 3.0) as usize;
        let mut p = KMeansParameters::default().with_k(k).with_max_iter(num(o.get("maxIter"), 100.0) as usize);
        if let Some(s) = seed {
            p.seed = Some(s);
        }
        let inner = Inner::KMeans(KMeans::fit(&xm, p).map_err(fail)?);
        return Ok(Saved { kind: kind.into(), labels: Vec::new(), features, inner });
    }
    Err(format!(
        "ml.train: unknown model '{}' ({})",
        kind,
        CLASSIFIERS.iter().chain(REGRESSORS).chain(&["kmeans"]).copied().collect::<Vec<_>>().join(" ")
    ))
}

fn svc_predict(x: &[Vec<f64>], y: &[i32], c: f64, kernel: &str, gamma: f64, q: &[Vec<f64>]) -> Result<Vec<f64>, String> {
    let xm = dense(x)?;
    let qm = dense(q)?;
    let yv = y.to_vec();
    let params = match kernel {
        "linear" => SVCParameters::default().with_c(c).with_kernel(Kernels::linear()),
        "rbf" => SVCParameters::default().with_c(c).with_kernel(Kernels::rbf().with_gamma(gamma)),
        other => return Err(format!("ml.train: 'kernel' must be \"linear\" or \"rbf\", got '{}'", other)),
    };
    let svc = SVC::fit(&xm, &yv, &params).map_err(fail)?;
    svc.predict(&qm).map_err(fail)
}

impl Saved {
    fn predict_raw(&self, x: &[Vec<f64>]) -> Result<Vec<f64>, String> {
        let xm = dense(x)?;
        let cls = |v: Vec<u32>| v.into_iter().map(|c| c as f64).collect::<Vec<f64>>();
        Ok(match &self.inner {
            Inner::Logistic(m) => cls(m.predict(&xm).map_err(fail)?),
            Inner::Knn(m) => cls(m.predict(&xm).map_err(fail)?),
            Inner::Tree(m) => cls(m.predict(&xm).map_err(fail)?),
            Inner::Forest(m) => cls(m.predict(&xm).map_err(fail)?),
            Inner::NaiveBayes(m) => cls(m.predict(&xm).map_err(fail)?),
            Inner::Svm(tx, ty, c, k, g) => svc_predict(tx, ty, *c, k, *g, x)?.into_iter().map(|v| if v > 0.0 { 1.0 } else { 0.0 }).collect(),
            Inner::Linear(m) => m.predict(&xm).map_err(fail)?,
            Inner::Ridge(m) => m.predict(&xm).map_err(fail)?,
            Inner::ForestRegressor(m) => m.predict(&xm).map_err(fail)?,
            Inner::KMeans(m) => cls(m.predict(&xm).map_err(fail)?),
        })
    }

    fn classifier(&self) -> bool {
        CLASSIFIERS.contains(&self.kind.as_str())
    }

    fn check(&self, x: &[Vec<f64>]) -> Result<(), String> {
        if x[0].len() != self.features {
            return Err(io_err!("predict: the model expects {} features, got {}", self.features, x[0].len()));
        }
        Ok(())
    }
}

/// `model.<method>(this, args…)`.
pub fn model_method(this: &J, method: &str, a: &[J]) -> R {
    let obj = get(this).ok_or_else(|| format!("{}: the model was released (or is not a Model)", method))?;
    let Obj::Model(m) = &*obj else { return Err(format!("{}: expected a Model, got '{}'", method, type_name(this))) };
    match method {
        // predict(X) → labels (classifiers), numbers (regressors) or cluster ids (kmeans) · predict(row) → one value
        "predict" => {
            max_args(a, 1, "predict")?;
            let single = matches!(a.first(), Some(J::Array(l)) if l.first().is_some_and(|v| v.is_number() || crate::special_float(v).is_some()));
            let x = if single { matrix(&J::Array(vec![a[0].clone()]), "predict")? } else { matrix(a.first().unwrap_or(&J::Null), "predict")? };
            m.check(&x)?;
            let raw = m.predict_raw(&x)?;
            let out: Vec<J> = if m.classifier() {
                raw.iter().map(|c| m.labels.get(*c as usize).cloned().unwrap_or(J::Null)).collect()
            } else if m.kind == "kmeans" {
                raw.iter().map(|c| J::from(*c as i64)).collect()
            } else {
                raw.into_iter().map(fnum).collect()
            };
            Ok(if single { out.into_iter().next().unwrap_or(J::Null) } else { J::Array(out) })
        }
        // score(X, y) → accuracy (classifiers) or R² (regressors)
        "score" => {
            max_args(a, 2, "score")?;
            let x = matrix(a.first().unwrap_or(&J::Null), "score")?;
            m.check(&x)?;
            let Some(J::Array(y)) = a.get(1) else { return Err("score(X, y)".into()) };
            let raw = m.predict_raw(&x)?;
            if m.classifier() {
                let ok = raw.iter().zip(y.iter()).filter(|(c, t)| m.labels.get(**c as usize).map(key) == Some(key(t))).count();
                Ok(fnum(ok as f64 / y.len().max(1) as f64))
            } else {
                let t: Vec<f64> = y.iter().map(|v| num(Some(v), f64::NAN)).collect();
                Ok(fnum(r2(&t, &raw)))
            }
        }
        "save" => {
            max_args(a, 1, "save")?;
            let path = str_arg(a, 0, "save")?;
            let text = serde_json::to_string(&**m).map_err(|e| io_err!("ml: cannot save the model: {}", e))?;
            std::fs::write(&path, text).map_err(|e| io_err!("model.save: {}: {}", path, e))?;
            Ok(J::Null)
        }
        "toString" => Ok(J::from(format!("<Model {} features={}>", m.kind, m.features))),
        other => Err(format!("method '{}' does not exist on Model (predict score save)", other)),
    }
}

/// `scaler.<method>(this, args…)`: transform(X) · inverse(X).
pub fn scaler_method(this: &J, method: &str, a: &[J]) -> R {
    let obj = get(this).ok_or_else(|| format!("{}: the scaler was released (or is not a Scaler)", method))?;
    let Obj::Scaler(s) = &*obj else { return Err(format!("{}: expected a Scaler, got '{}'", method, type_name(this))) };
    let inverse = match method {
        "transform" => false,
        "inverse" => true,
        other => return Err(format!("method '{}' does not exist on Scaler (transform inverse)", other)),
    };
    let x = matrix(a.first().unwrap_or(&J::Null), method)?;
    if x[0].len() != s.mean.len() {
        return Err(format!("{}: the scaler was fit on {} features, got {}", method, s.mean.len(), x[0].len()));
    }
    let f = |j: usize, v: f64| -> f64 {
        if s.minmax {
            let span = s.max[j] - s.min[j];
            let span = if span == 0.0 { 1.0 } else { span };
            if inverse { v * span + s.min[j] } else { (v - s.min[j]) / span }
        } else {
            let sd = if s.std[j] == 0.0 { 1.0 } else { s.std[j] };
            if inverse { v * sd + s.mean[j] } else { (v - s.mean[j]) / sd }
        }
    };
    Ok(J::Array(x.iter().map(|r| J::Array(r.iter().enumerate().map(|(j, v)| fnum(f(j, *v))).collect())).collect()))
}
