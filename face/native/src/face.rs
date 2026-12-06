//! Face detection and recognition — the algorithms of the old built-in
//! `fogu:face` module, unchanged:
//!
//! - detection: SeetaFace (rustface); the model is embedded in the library;
//! - recognition: 128-number embeddings from the SFace ONNX model (OpenCV
//!   Zoo, Apache-2.0) run by tract; downloaded once to `$FOGU_HOME/models`
//!   (or given with `face.useModel(path)` / `FOGU_FACE_MODEL`).

use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use base64::Engine;
use image::RgbaImage;
use serde_json::{Map, json};
use tract_onnx::prelude::*;

use crate::{J, Obj, R, max_args, min_args, opt_arg, str_arg, type_name};

const DETECTOR: &[u8] = include_bytes!("../models/seeta_fd_frontal_v1.0.bin");
const MODEL_FILE: &str = "face_recognition_sface_2021dec.onnx";
const MODEL_URL: &str = "https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models/face_recognition_sface/face_recognition_sface_2021dec.onnx";
const MODEL_SHA256: &str = "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79";
/// cosine similarity above which two SFace embeddings are the same person
pub const SAME: f64 = 0.363;
/// download timeout (seconds) when neither the call nor `FOGU_FACE_TIMEOUT` gives one
const DOWNLOAD_TIMEOUT: u64 = 600;
const CONNECT_TIMEOUT: u64 = 30;
/// the SFace model is 38 MB; refuse anything far bigger
const MAX_MODEL_BYTES: u64 = 256 << 20;

type Plan = Arc<TypedRunnableModel>;

static MODEL_PATH: Mutex<Option<String>> = Mutex::new(None);
static PLAN: Mutex<Option<Plan>> = Mutex::new(None);
/// the parsed detector model (parsed once, cloned for each detection)
static SEETA: LazyLock<Result<rustface::Model, String>> = LazyLock::new(|| rustface::read_model(DETECTOR).map_err(|e| format!("face: detector model: {}", e)));

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn b64() -> &'static base64::engine::GeneralPurpose {
    &base64::engine::general_purpose::STANDARD
}

// ===================================================================
// module functions
// ===================================================================

pub fn module(name: &str, a: &[J]) -> R {
    match name {
        // detect(image | path, { minSize = 40, threshold = 2.0, step = 4 }) → faces, largest first
        "detect" => {
            min_args(a, 1, "face.detect")?;
            max_args(a, 2, "face.detect")?;
            let img = image_of(&a[0], "face.detect")?;
            let faces = detect(&img, opt_arg(a, 1))?;
            Ok(J::Array(faces.iter().map(face_value).collect()))
        }
        // crop(image | path, face?, { margin = 0.2, size, format = "png" }) → encoded image
        "crop" => {
            min_args(a, 1, "face.crop")?;
            max_args(a, 3, "face.crop")?;
            let img = image_of(&a[0], "face.crop")?;
            let f = match a.get(1).filter(|v| v.as_object().is_some_and(|m| m.contains_key("x"))) {
                Some(v) => face_of(v)?,
                None => largest(&img)?,
            };
            let o = a.iter().skip(1).find(|v| v.as_object().is_some_and(|m| !m.contains_key("x")));
            let margin = num_opt(o, "margin").unwrap_or(0.2);
            let mut c = crop_square(&img, &f, margin);
            if let Some(s) = num_opt(o, "size") {
                c = image::imageops::resize(&c, s as u32, s as u32, image::imageops::FilterType::Triangle);
            }
            let fmt = o.and_then(|o| o.get("format")).and_then(J::as_str).unwrap_or("png");
            encode(c, fmt)
        }
        // embed(image | path, face?) → 128 numbers (error value when no face is found)
        "embed" => {
            min_args(a, 1, "face.embed")?;
            max_args(a, 2, "face.embed")?;
            let img = image_of(&a[0], "face.embed")?;
            let f = match opt_arg(a, 1) {
                Some(v) => face_of(v)?,
                None => largest(&img)?,
            };
            Ok(emb_value(embed(&img, &f)?))
        }
        // embedAll(image | path) → [{ face, embedding }] for every face
        "embedAll" => {
            min_args(a, 1, "face.embedAll")?;
            max_args(a, 2, "face.embedAll")?;
            let img = image_of(&a[0], "face.embedAll")?;
            let mut out = Vec::new();
            for f in detect(&img, opt_arg(a, 1))? {
                let emb = embed(&img, &f)?;
                out.push(json!({ "face": face_value(&f), "embedding": emb_value(emb) }));
            }
            Ok(J::Array(out))
        }
        // compare(a, b, { threshold }) — embeddings, images or paths → { similarity, same }
        "compare" => {
            min_args(a, 2, "face.compare")?;
            max_args(a, 3, "face.compare")?;
            let x = embedding_of(&a[0])?;
            let y = embedding_of(&a[1])?;
            let th = num_opt(a.get(2), "threshold").unwrap_or(SAME);
            let s = cosine(&x, &y);
            Ok(json!({ "similarity": round4(s), "same": s >= th }))
        }
        "similarity" => {
            min_args(a, 2, "face.similarity")?;
            let x = embedding_of(&a[0])?;
            let y = embedding_of(&a[1])?;
            Ok(json!(round4(cosine(&x, &y))))
        }
        // useModel(path) — a local SFace-compatible ONNX model (input 1x3x112x112, output 128)
        "useModel" => {
            let p = str_arg(a, 0, "face.useModel")?;
            if !std::path::Path::new(&p).is_file() {
                return Err(io_err!("face.useModel: {} not found", p));
            }
            *lock(&MODEL_PATH) = Some(p);
            *lock(&PLAN) = None;
            Ok(J::Null)
        }
        // download({ timeout }) → the model path (downloads it now instead of on the first embed)
        "download" => {
            max_args(a, 1, "face.download")?;
            model_path(num_opt(a.first(), "timeout")).map(J::from)
        }
        // modelPath() → where the model is (or will be downloaded), without downloading
        "modelPath" => Ok(J::from(model_location().0)),
        "db" => {
            max_args(a, 1, "face.db")?;
            let th = num_opt(opt_arg(a, 0), "threshold").unwrap_or(SAME);
            Ok(crate::put(Obj::Db(Mutex::new(FaceDb { people: Vec::new(), threshold: th }))))
        }
        "threshold" => Ok(json!(SAME)),
        _ => Err(format!("face: unknown function 'face.{}'", name)),
    }
}

fn round4(f: f64) -> f64 {
    (f * 10000.0).round() / 10000.0
}

fn num(v: &J) -> Option<f64> {
    v.as_f64()
}

fn num_opt(v: Option<&J>, k: &str) -> Option<f64> {
    v?.as_object()?.get(k).and_then(num)
}

fn emb_value(e: Vec<f32>) -> J {
    J::Array(e.into_iter().map(|x| json!(x as f64)).collect())
}

/// An image given as a path (str) or as encoded bytes (`{"$b64": …}`).
fn image_of(v: &J, what: &str) -> Result<RgbaImage, String> {
    match v {
        J::String(p) => image::open(p).map(|i| i.to_rgba8()).map_err(|e| io_err!("{}: {}: {}", what, p, e)),
        J::Object(o) if o.get("$b64").is_some_and(J::is_string) => {
            let s = o["$b64"].as_str().unwrap_or("");
            let bytes = b64().decode(s).map_err(|e| io_err!("{}: cannot decode the image: {}", what, e))?;
            image::load_from_memory(&bytes).map(|i| i.to_rgba8()).map_err(|e| io_err!("{}: cannot decode the image: {}", what, e))
        }
        other => Err(format!("{}: expected an Image, got '{}'", what, type_name(other))),
    }
}

/// `{"$b64", "format", "width", "height"}`: the image encoded in `fmt`.
fn encode(img: RgbaImage, fmt: &str) -> R {
    let format = image::ImageFormat::from_extension(fmt).ok_or_else(|| format!("face.crop: unknown image format '{}'", fmt))?;
    let (w, h) = img.dimensions();
    let dynimg = image::DynamicImage::ImageRgba8(img);
    // JPEG has no alpha channel
    let dynimg = if format == image::ImageFormat::Jpeg { image::DynamicImage::ImageRgb8(dynimg.to_rgb8()) } else { dynimg };
    let mut out = Vec::new();
    dynimg.write_to(&mut std::io::Cursor::new(&mut out), format).map_err(|e| io_err!("face.crop: {}", e))?;
    Ok(json!({ "$b64": b64().encode(&out), "format": fmt, "width": w, "height": h }))
}

#[derive(Clone, Copy)]
struct Face {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    score: f64,
}

fn face_value(f: &Face) -> J {
    json!({ "x": f.x, "y": f.y, "width": f.w, "height": f.h, "score": round4(f.score) })
}

fn face_of(v: &J) -> Result<Face, String> {
    let Some(m) = v.as_object() else { return Err("face: expected a face { x, y, width, height }".into()) };
    let n = |k: &str| m.get(k).and_then(num).ok_or_else(|| format!("face: the face has no '{}'", k));
    Ok(Face { x: n("x")? as i32, y: n("y")? as i32, w: n("width")?.max(1.0) as u32, h: n("height")?.max(1.0) as u32, score: n("score").unwrap_or(0.0) })
}

fn detect(img: &RgbaImage, o: Option<&J>) -> Result<Vec<Face>, String> {
    let model = SEETA.as_ref().map_err(|e| e.clone())?.clone();
    let mut d = rustface::create_detector_with_model(model);
    d.set_min_face_size((num_opt(o, "minSize").unwrap_or(40.0) as u32).max(20));
    d.set_score_thresh(num_opt(o, "threshold").unwrap_or(2.0));
    d.set_pyramid_scale_factor(0.8);
    let step = (num_opt(o, "step").unwrap_or(4.0) as u32).max(1);
    d.set_slide_window_step(step, step);
    // big photos are scaled down for speed (faces stay detectable)
    let (w, h) = img.dimensions();
    let scale = (1200.0 / w.max(h) as f64).min(1.0);
    let small = if scale < 1.0 {
        image::imageops::resize(img, (w as f64 * scale) as u32, (h as f64 * scale) as u32, image::imageops::FilterType::Triangle)
    } else {
        img.clone()
    };
    let gray = image::DynamicImage::ImageRgba8(small).to_luma8();
    let (gw, gh) = gray.dimensions();
    if gw < 20 || gh < 20 {
        return Ok(Vec::new());
    }
    let data = rustface::ImageData::new(gray.as_raw(), gw, gh);
    let mut faces: Vec<Face> = d
        .detect(&data)
        .into_iter()
        .map(|f| {
            let b = f.bbox();
            Face {
                x: (b.x() as f64 / scale).round() as i32,
                y: (b.y() as f64 / scale).round() as i32,
                w: (b.width() as f64 / scale).round() as u32,
                h: (b.height() as f64 / scale).round() as u32,
                score: f.score(),
            }
        })
        .collect();
    faces.sort_by(|a, b| (b.w * b.h).cmp(&(a.w * a.h)));
    Ok(faces)
}

fn largest(img: &RgbaImage) -> Result<Face, String> {
    detect(img, None)?.into_iter().next().ok_or_else(|| io_err!("face: no face found in the image"))
}

/// A square around the face, `margin` (fraction of the size) on each side,
/// clamped to the image.
fn crop_square(img: &RgbaImage, f: &Face, margin: f64) -> RgbaImage {
    let (iw, ih) = img.dimensions();
    let side = (f.w.max(f.h) as f64 * (1.0 + 2.0 * margin)).round() as i64;
    let cx = f.x as i64 + f.w as i64 / 2;
    let cy = f.y as i64 + f.h as i64 / 2;
    let x0 = (cx - side / 2).clamp(0, iw as i64 - 1);
    let y0 = (cy - side / 2).clamp(0, ih as i64 - 1);
    let w = side.min(iw as i64 - x0).max(1);
    let h = side.min(ih as i64 - y0).max(1);
    image::imageops::crop_imm(img, x0 as u32, y0 as u32, w as u32, h as u32).to_image()
}

// ===================================================================
// recognition model
// ===================================================================

/// Where the SFace model is: `(path, explicit)` — explicit when it comes from
/// `useModel` or `FOGU_FACE_MODEL` (never downloaded).
fn model_location() -> (String, bool) {
    if let Some(p) = lock(&MODEL_PATH).clone() {
        return (p, true);
    }
    if let Ok(p) = std::env::var("FOGU_FACE_MODEL") {
        if !p.is_empty() {
            return (p, true);
        }
    }
    let home = std::env::var("FOGU_HOME").ok().filter(|h| !h.is_empty()).map(std::path::PathBuf::from).unwrap_or_else(|| {
        let h = std::env::var_os("HOME").filter(|h| !h.is_empty()).or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default();
        std::path::PathBuf::from(h).join(".fogu")
    });
    (home.join("models").join(MODEL_FILE).to_string_lossy().to_string(), false)
}

/// The download timeout: the call's `{ timeout }`, `FOGU_FACE_TIMEOUT` or 600 s.
fn download_timeout(t: Option<f64>) -> Duration {
    let env = std::env::var("FOGU_FACE_TIMEOUT").ok().and_then(|s| s.trim().parse::<f64>().ok());
    let secs = t.or(env).filter(|s| s.is_finite() && *s > 0.0).unwrap_or(DOWNLOAD_TIMEOUT as f64);
    Duration::from_secs_f64(secs)
}

/// The SFace model: a local file, or downloaded (and checked) once.
fn model_path(timeout: Option<f64>) -> Result<String, String> {
    let (p, explicit) = model_location();
    let path = std::path::PathBuf::from(&p);
    if explicit || path.is_file() {
        return Ok(p);
    }
    let dir = path.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    std::fs::create_dir_all(&dir).map_err(|e| io_err!("face: cannot create {}: {}", dir.display(), e))?;
    eprintln!("[face] downloading the recognition model (38 MB, once) to {}", path.display());
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(CONNECT_TIMEOUT)).timeout(download_timeout(timeout)).build();
    let resp = agent.get(MODEL_URL).call().map_err(|e| io_err!("face: model download failed: {}", e))?;
    let mut bytes = Vec::new();
    use std::io::Read;
    resp.into_reader().take(MAX_MODEL_BYTES).read_to_end(&mut bytes).map_err(|e| io_err!("face: model download failed: {}", e))?;
    use sha2::Digest;
    let sum: String = sha2::Sha256::digest(&bytes).iter().map(|b| format!("{:02x}", b)).collect();
    if sum != MODEL_SHA256 {
        return Err(io_err!("face: the downloaded model has a wrong checksum ({})", sum));
    }
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, &bytes).map_err(|e| io_err!("face: {}", e))?;
    std::fs::rename(&tmp, &path).map_err(|e| io_err!("face: {}", e))?;
    Ok(p)
}

fn plan() -> Result<Plan, String> {
    if let Some(p) = lock(&PLAN).clone() {
        return Ok(p);
    }
    let path = model_path(None)?;
    let p = tract_onnx::onnx()
        .model_for_path(&path)
        .and_then(|m| m.with_input_fact(0, f32::fact([1, 3, 112, 112]).into()))
        .and_then(|m| m.into_optimized())
        .and_then(|m| m.into_runnable())
        .map_err(|e| io_err!("face: cannot load the model {}: {}", path, e))?;
    *lock(&PLAN) = Some(p.clone());
    Ok(p)
}

fn embed(img: &RgbaImage, f: &Face) -> Result<Vec<f32>, String> {
    let crop = crop_square(img, f, 0.08);
    let face = image::imageops::resize(&crop, 112, 112, image::imageops::FilterType::Triangle);
    let input: Tensor = tract_ndarray::Array4::from_shape_fn((1, 3, 112, 112), |(_, c, y, x)| face.get_pixel(x as u32, y as u32).0[c] as f32).into();
    let p = plan()?;
    let out = p.run(tvec!(input.into())).map_err(|e| io_err!("face: {}", e))?;
    let v = out[0].to_plain_array_view::<f32>().map_err(|e| io_err!("face: {}", e))?;
    Ok(v.iter().copied().collect())
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum();
    let na: f64 = a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    let nb: f64 = b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    if na == 0.0 || nb == 0.0 { 0.0 } else { dot / (na * nb) }
}

/// An embedding (list of numbers), an image or a path.
fn embedding_of(v: &J) -> Result<Vec<f32>, String> {
    match v {
        J::Array(l) => l.iter().map(|x| num(x).map(|f| f as f32).ok_or_else(|| "face: an embedding is a list of numbers".to_string())).collect(),
        other => {
            let img = image_of(other, "face")?;
            let f = largest(&img)?;
            embed(&img, &f)
        }
    }
}

// ===================================================================
// FaceDb
// ===================================================================

pub struct FaceDb {
    people: Vec<(String, Vec<f32>)>,
    threshold: f64,
}

impl FaceDb {
    /// The fields the Fogu wrapper keeps: `size names threshold`.
    pub fn state(&self) -> J {
        let mut n: Vec<String> = self.people.iter().map(|p| p.0.clone()).collect();
        n.dedup();
        let mut m = Map::new();
        m.insert("size".into(), J::from(self.people.len()));
        m.insert("names".into(), J::from(n));
        m.insert("threshold".into(), json!(self.threshold));
        J::Object(m)
    }
}

pub fn db_method(this: &J, method: &str, a: &[J]) -> R {
    let obj = crate::get(this).ok_or("FaceDb: the database was released (free() was called)")?;
    let Obj::Db(db) = &*obj;
    let mut db = lock(db);
    match method {
        // add(name, image | path | embedding) — several samples per person improve matching
        "add" => {
            max_args(a, 2, "add")?;
            let name = str_arg(a, 0, "add")?;
            let emb = embedding_of(a.get(1).ok_or("add(name, image)")?)?;
            db.people.push((name, emb));
            Ok(db.state())
        }
        // identify(image | path | embedding) → { name, similarity } or nil
        "identify" => {
            max_args(a, 1, "identify")?;
            let emb = embedding_of(a.first().ok_or("identify(image)")?)?;
            let best = db.people.iter().map(|(n, e)| (n, cosine(&emb, e))).max_by(|x, y| x.1.partial_cmp(&y.1).unwrap_or(std::cmp::Ordering::Equal));
            Ok(match best {
                Some((n, s)) if s >= db.threshold => json!({ "name": n, "similarity": round4(s) }),
                _ => J::Null,
            })
        }
        "remove" => {
            let name = str_arg(a, 0, "remove")?;
            db.people.retain(|p| p.0 != name);
            Ok(db.state())
        }
        "save" => {
            let path = str_arg(a, 0, "save")?;
            let j = json!({ "threshold": db.threshold, "people": db.people.iter().map(|(n, e)| json!({ "name": n, "embedding": e })).collect::<Vec<_>>() });
            std::fs::write(&path, j.to_string()).map_err(|e| io_err!("faceDb.save: {}: {}", path, e))?;
            Ok(J::Null)
        }
        "load" => {
            let path = str_arg(a, 0, "load")?;
            let text = std::fs::read_to_string(&path).map_err(|e| io_err!("faceDb.load: {}: {}", path, e))?;
            let j: J = serde_json::from_str(&text).map_err(|e| io_err!("faceDb.load: {}: {}", path, e))?;
            db.people = j["people"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|p| (p["name"].as_str().unwrap_or("").to_string(), p["embedding"].as_array().map(|e| e.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect()).unwrap_or_default()))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(t) = j["threshold"].as_f64() {
                db.threshold = t;
            }
            Ok(db.state())
        }
        "state" => Ok(db.state()),
        other => Err(format!("method '{}' does not exist on FaceDb (add identify remove save load)", other)),
    }
}
