# face

Find faces in photos and tell people apart, from [Fogu](../../lang).
`face.detect` returns a box for every face in a picture (SeetaFace, no
download, no GPU). `face.compare`, `face.embedding` and the `face.db()`
gallery answer "is this the same person?" and "who is this?" with 128-number
face embeddings (the SFace model, downloaded once). Use it to count or crop
faces, blur or annotate them, sort a photo folder by person, or check a
selfie against a known photo. It runs on the CPU, offline after the first
recognition call, and takes paths, encoded bytes or `fogu:image` Images.

## Quick start

```sh
fogu add face
```

Save this as `hello.fg` next to a photo (here
[`examples/data/group.jpg`](examples/data/group.jpg)) and run `fogu hello.fg`:

```fogu
import face from "face"

const faces = face.detect("group.jpg")?        // [{ x, y, width, height, score }], largest first
print(len(faces), "faces; largest:", faces[0])

const first = face.crop("group.jpg", faces[0], { size: 128 })?
first.save("face.png")?
print("saved face.png", first.width, "x", first.height)
```

Output:

```text
10 faces; largest: {height: 50, score: 9.2083, width: 50, x: 211, y: 92}
saved face.png 128 x 128
```

Detection works right away. The first call that recognizes faces (`compare`,
`embedding`, `db.add`…) downloads the 38 MB recognition model once (see
[The recognition model](#the-recognition-model)).

## Examples

Each example is a runnable file in [`examples/`](examples). Run them from
that folder (`cd examples && fogu 01-detect.fg`); they read the sample photos
in [`examples/data/`](examples/data) and write their results to
`examples/out/`. Examples 05, 06, 07 and 09 need the recognition model.

The sample photos are cut from the 1927 Solvay Conference photograph (public
domain, see [Licenses](#licenses-and-origin-of-the-data)): `group.jpg` is the
middle of the first two rows, `known/` holds one portrait each of Marie Curie,
Albert Einstein and Hendrik Lorentz, `einstein-2.jpg` is a different crop of
Einstein (mirrored, darker, more contrast) and `langevin.jpg` is Paul
Langevin, who is not in `known/`.

### 1. Detect faces in a photo

The basic call: every face's box and detection score, largest face first.
[`01-detect.fg`](examples/01-detect.fg)

```fogu
import face from "face"

const faces = face.detect("data/group.jpg")?     // largest face first
print(`found ${len(faces)} faces`)
for f in faces.slice(0, 3) {
    print(`  at (${f.x}, ${f.y}) size ${f.width}x${f.height} score ${f.score}`)
}
```

```text
found 10 faces
  at (211, 92) size 50x50 score 9.2083
  at (486, 87) size 49x49 score 10.4023
  at (71, 89) size 47x47 score 4.6712
```

### 2. Tune detection

Trade missed faces for false alarms with `threshold`, scan more finely with
`step`, and filter the results by score or size.
[`02-options.fg`](examples/02-options.fg)

```fogu
import face from "face"

const photo = "data/group.jpg"
print("default          ", len(face.detect(photo)?))
print("threshold 8.0    ", len(face.detect(photo, { threshold: 8.0 })?))   // fewer, surer faces
print("step 2           ", len(face.detect(photo, { step: 2 })?))          // finer, slower scan

// filter by score or by size yourself
const faces = face.detect(photo)?
print("score > 10       ", len(faces.filter((f) => f.score > 10.0)))
print("at least 45 px   ", len(faces.filter((f) => f.width >= 45)))
```

```text
default           10
threshold 8.0     6
step 2            11
score > 10        4
at least 45 px    5
```

### 3. Crop every face to a file

Square thumbnails for an avatar picker, a dataset or a review page.
[`03-crop.fg`](examples/03-crop.fg)

```fogu
import face from "face"
import fs from "fogu:fs"
import image from "fogu:image"

const photo = "data/group.jpg"
fs.mkdir("out")?
const faces = face.detect(photo)?
for i, f in faces {
    // margin: extra space around the box (0.2 = 20 %); size: output side in px
    const thumb = face.crop(photo, f, { margin: 0.3, size: 96 })?   // a fogu:image Image
    thumb.save(`out/face-${i + 1}.png`)?
}
print(`saved ${len(faces)} crops`)
print(image.info("out/face-1.png")?)

// without fogu:image: the encoded bytes, ready to send or store
const jpg = face.cropBytes(photo, nil, { size: 128, format: "jpg" })?   // nil = largest face
print(typeof(jpg), len(jpg) > 1000)
```

```text
saved 10 crops
{format: png, height: 96, width: 96}
buffer true
```

### 4. Draw boxes on a photo

The boxes are plain numbers, so `fogu:image` can draw them (or blur the
region, or paste a sticker on it). [`04-annotate.fg`](examples/04-annotate.fg)

```fogu
import face from "face"
import fs from "fogu:fs"
import image from "fogu:image"

const img = image.open("data/group.jpg")?
const faces = face.detect(img)?
for i, f in faces {
    img.rect(f.x, f.y, f.width, f.height, { stroke: "#22c55e", width: 3 })
    img.rect(f.x, f.y - 18, 24, 18, { fill: "#22c55e" })                  // a label tab
    img.text(str(i + 1), f.x + 4, f.y - 17, { size: 14, color: "white", bold: true })
}
fs.mkdir("out")?
img.save("out/annotated.jpg")?
print(`annotated ${len(faces)} faces`, image.info("out/annotated.jpg")?)
```

```text
annotated 10 faces {format: jpg, height: 220, width: 660}
```

### 5. Are two photos the same person?

`compare` finds the largest face in each image and compares their
embeddings. [`05-compare.fg`](examples/05-compare.fg)

```fogu
import face from "face"

const a = "data/known/einstein.jpg"
print("einstein-2:", face.compare(a, "data/einstein-2.jpg")?)
print("langevin  :", face.compare(a, "data/langevin.jpg")?)

// `same` means similarity >= threshold (default face.threshold = 0.363).
// Old or low-resolution photos need a stricter one (0.5 in the next examples).
print("similarity only:", face.similarity(a, "data/einstein-2.jpg")?)
```

```text
einstein-2: {same: true, similarity: 0.8497}
langevin  : {same: false, similarity: 0.3137}
similarity only: 0.8497
```

### 6. A "known faces" gallery

Enroll one or more photos per person, identify new photos, and save the
gallery to JSON for the next run. [`06-gallery.fg`](examples/06-gallery.fg)

```fogu
import face from "face"
import fs from "fogu:fs"
import path from "fogu:path"

const db = face.db({ threshold: 0.5 })                    // stricter than 0.363, see Limitations
for file in fs.list("data/known")? {
    const name = file.replace(".jpg", "")
    db.add(name, path.join("data/known", file))?          // one embedding per photo
}
print(db.toString(), db.names)

for photo in ["data/einstein-2.jpg", "data/langevin.jpg"] {
    const who = db.identify(photo)?                        // nil when nobody matches
    if who == nil {
        print(photo, "-> unknown")
    } else {
        print(photo, "->", who.name, who.similarity)
    }
}

// keep the gallery for later runs
fs.mkdir("out")?
db.save("out/gallery.json")?
const again = face.db()                                    // load() restores the threshold too
again.load("out/gallery.json")?
print("reloaded:", again.names, again.threshold)
db.free()                                                  // databases live in native memory
again.free()
```

```text
<FaceDb size=3 threshold=0.5> [curie, einstein, lorentz]
data/einstein-2.jpg -> einstein 0.8497
data/langevin.jpg -> unknown
reloaded: [curie, einstein, lorentz] 0.5
```

Calling `db.add` again with the same name adds another photo of that person
(`db.size` counts photos, `db.names` people); `identify` returns the best
match over all of them.

### 7. Name everyone in a group photo

`embedAll` gives every face with its embedding in one call; identify each
one and draw the names. [`07-label-group.fg`](examples/07-label-group.fg)

```fogu
import face from "face"
import fs from "fogu:fs"
import image from "fogu:image"
import path from "fogu:path"

const db = face.db({ threshold: 0.5 })                    // stricter than 0.363, see Limitations
for file in fs.list("data/known")? {
    db.add(file.replace(".jpg", ""), path.join("data/known", file))?
}

const img = image.open("data/group.jpg")?
const everyone = face.embedAll(img)?          // [{ face, embedding }] for every face
let named = 0
for item in everyone {
    const f = item.face
    const who = db.identify(item.embedding)?
    let color = "#94a3b8"                      // grey: not in the gallery
    if who != nil {
        color = "#f97316"
    }
    img.rect(f.x, f.y, f.width, f.height, { stroke: color, width: 2 })
    if who != nil {
        named += 1
        img.text(who.name, f.x, f.y + f.height + 14, { size: 14, color: color, bold: true })
        print(who.name, "at", f.x, f.y, "similarity", who.similarity)
    }
}
fs.mkdir("out")?
img.save("out/labeled.jpg")?
print(`${named} of ${len(everyone)} faces named`)
db.free()
```

```text
lorentz at 211 92 similarity 0.7207
curie at 71 89 similarity 0.6058
einstein at 362 86 similarity 0.8505
3 of 10 faces named
```

### 8. Process a folder

Go through every file, keep going when one is not an image.
[`08-folder.fg`](examples/08-folder.fg)

```fogu
import face from "face"
import fs from "fogu:fs"
import path from "fogu:path"

// `?` inside a helper turns any failure into an error value for the caller
fn countFaces(file) {
    const faces = face.detect(file)?
    return len(faces), nil
}

fn scan(dir) {
    let total = 0
    for name in fs.list(dir)? {
        const file = path.join(dir, name)
        if fs.isDir(file) {
            continue
        }
        const [n, err] = countFaces(file)
        if err != nil {
            print(`  ${name}: skipped (${err.message})`)
            continue
        }
        print(`  ${name}: ${n}`)
        total += n
    }
    return total, nil
}

fs.writeText("data/notes.txt", "not an image")?     // a file that is not a photo
print("data/")
const top = scan("data")?
print("data/known/")
const known = scan("data/known")?
print("total faces:", top + known)
fs.remove("data/notes.txt")?
```

```text
data/
  einstein-2.jpg: 1
  group.jpg: 10
  langevin.jpg: 1
  notes.txt: skipped (face.detect: data/notes.txt: The file extension `."txt"` was not recognized as an image format)
data/known/
  curie.jpg: 1
  einstein.jpg: 1
  lorentz.jpg: 1
total faces: 15
```

Why the `countFaces` helper: see
[`const [v, err] = face.detect(…)` gives strange values](#const-v-err--facedetect-gives-strange-values).

### 9. Store embeddings, compare numbers

An embedding is 128 numbers. Compute it once per photo, store it (JSON, a
database), and later comparisons need neither the image nor the model run.
Images can also be bytes in memory, such as an upload.
[`09-embeddings.fg`](examples/09-embeddings.fg)

```fogu
import face from "face"
import fs from "fogu:fs"
import image from "fogu:image"
import json from "fogu:json"

// images can also be bytes in memory (an upload, a download, a database blob)
const photo = image.open("data/einstein-2.jpg")?
const upload = photo.encode("png")
print(typeof(upload))

const index = {}
index.einstein = face.embedding("data/known/einstein.jpg")?
index.curie = face.embedding("data/known/curie.jpg")?
index.upload = face.embedding(upload)?
print(len(index.einstein), "numbers per face")

fs.mkdir("out")?
fs.writeText("out/embeddings.json", json.stringify(index))?      // store them anywhere

const saved = json.parse(fs.readText("out/embeddings.json")?)
for name in ["einstein", "curie"] {
    print(name, face.compare(saved.upload, saved[name], { threshold: 0.5 })?)
}
```

```text
buffer
128 numbers per face
einstein {same: true, similarity: 0.8497}
curie {same: false, similarity: 0.3299}
```

A camera is not supported: the library reads images, not video devices.
Grab frames with another tool (for example `ffmpeg -i /dev/video0 -frames:v 1
frame.jpg` through `fogu:process`) and pass the file or its bytes.

## API reference

```fogu
import face from "face"
```

"→ error" means an `error` value is returned (`?` or a helper, see
[Troubleshooting](#troubleshooting)): unreadable images, no face found,
model download/load failures and file errors. Other failures (wrong argument
types…) stop the program. `image` is a path, a buffer or a `fogu:image`
Image (see [Images](#images)); a `face` is a map `{ x, y, width, height }`
as returned by `detect`.

### Detection and crops (no model download)

| Function | Result |
| --- | --- |
| `face.detect(image, { threshold = 2.0, step = 4, minSize = 40 })` | list · error — `[{ x, y, width, height, score }]`, largest first; `[]` when there is no face |
| `face.crop(image, face?, { margin = 0.2, size })` | `fogu:image` Image · error — a square around the face (the largest one when `face` is `nil` or missing); `size` resizes it |
| `face.cropBytes(image, face?, { margin = 0.2, size, format = "png" })` | buffer · error — the same crop encoded (`png jpg webp bmp gif tiff ico`) |

### Recognition (SFace model)

| Function | Result |
| --- | --- |
| `face.embedding(image, face?)` | list · error — 128 numbers for the face (largest when omitted); no face is an error value |
| `face.embedAll(image, detectOptions?)` | list · error — `[{ face, embedding }]` for every face |
| `face.compare(a, b, { threshold = 0.363 })` | `{ similarity, same }` · error — `a`, `b`: images, paths or embeddings; `same` is `similarity >= threshold` |
| `face.similarity(a, b)` | float · error — cosine similarity, about -1..1 |
| `face.threshold` | `0.363`, the SFace default |

### Face gallery (`FaceDb`)

| Function / method | Result |
| --- | --- |
| `face.db({ threshold = 0.363 })` | FaceDb |
| `db.add(name, image \| embedding)` | nil · error — several photos per name are allowed |
| `db.identify(image \| embedding)` | `{ name, similarity }` · `nil` (no match above the threshold) · error |
| `db.remove(name)` | nil — every photo of that person |
| `db.save(path) · db.load(path)` | nil · error — JSON; `load` replaces the people and the threshold |
| fields `db.names · db.size · db.threshold` | people · photos · threshold |
| `db.toString() · db.free() · db.close() · db.handle()` | `<FaceDb size=3 threshold=0.5>` · releases the native memory |

### Model and library

| Function | Result |
| --- | --- |
| `face.download({ timeout = 600 })` | str · error — downloads the model now; returns its path |
| `face.useModel(path)` | nil · error — use a local SFace-compatible ONNX file |
| `face.modelPath()` | str — where the model is or will be (no download) |
| `face.load() · face.loadLibrary()` | true · error — open the native library now |
| `face.setLibrary(path) · face.libraryPath()` | choose · tell the native library file |
| `face.handles() · face.freeAll()` | live FaceDb count · release them all |
| `face.version` | `"0.1.0"` |

### Images

Every function that takes an image accepts:

| Value | How it reaches the library |
| --- | --- |
| `"photo.jpg"` (a path) | the path; the library reads the file (fastest: nothing is copied) |
| a `buffer` with an encoded image (PNG, JPEG, WebP, GIF, BMP, ICO, TIFF) | `b.base64()` inside the JSON request |
| a `fogu:image` Image | `img.toBase64("png")` inside the JSON request (lossless: the same pixels) |

`face.crop` returns a `fogu:image` Image (the wrapper decodes the PNG the
library returns with `image.decode`). `face.cropBytes` returns the encoded
crop as a `buffer` instead, which skips `fogu:image` altogether.

Paths cost nothing; a buffer costs its base64 encoding; an Image costs a PNG
encoding first (~50–60 ms for a 2-megapixel photo). Prefer paths or buffers
in loops. (Why base64: `fogu:ffi` buffers are filled one Fogu call per byte,
while base64 is converted in native code on both sides, so it is much faster
despite the 33 % size overhead.)

### The recognition model

Detection never needs a download. The first call that computes an embedding
(`embedding`, `embedAll`, `compare`/`similarity`/`db.add`/`db.identify` with
an image, `download`) looks for the SFace model in this order:

1. `face.useModel(path)`: a local SFace-compatible ONNX model (input
   1×3×112×112, output 128);
2. `$FOGU_FACE_MODEL`;
3. the cache: **`$FOGU_HOME/models/face_recognition_sface_2021dec.onnx`**
   (`$FOGU_HOME` defaults to `~/.fogu`; on Windows `%USERPROFILE%\.fogu`).
   `face.modelPath()` prints the path without downloading.

When the cache is empty the model is downloaded from the OpenCV Zoo
(`media.githubusercontent.com`), its SHA-256 checked, written to a `.part`
file and renamed, with a message on stderr. Timeouts: 30 s to connect, and
600 s for the whole download unless `face.download({ timeout: seconds })` or
`$FOGU_FACE_TIMEOUT` (seconds) says otherwise. The download blocks the whole
program (an ffi call cannot yield to the Fogu scheduler), so servers should
call `face.download()` at start-up.

### Native handles are not garbage-collected

`face.db()` creates a database in the native library; the `FaceDb` struct only
holds a handle. Fogu has no finalizers, so **every database stays alive until
it is released**:

- `db.free()` (alias `db.close()`) releases one; using it afterwards stops the
  program;
- `face.freeAll()` releases every database;
- `face.handles()` counts the live ones (for leak checks).

Detection, crops, embeddings and comparisons create no handles. Scripts can
ignore this; long-running programs that create databases in a loop should
`free()` them.

## Troubleshooting

### `const [v, err] = face.detect(…)` gives strange values

`detect` and `embedAll` return a **list** on success, and destructuring a list
takes its items: `v` becomes the first face and `err` the second one (or
`nil`). The same holds for `embedding` (128 numbers) and for list-returning
standard functions such as `fs.list`. Use `?` (at the top level it stops the
script with the message), or wrap the call in a function that uses `?` and
returns a non-list value, as in [example 8](#8-process-a-folder).
Map results (`compare`, `identify`) and strings destructure as expected.

### `'list' has no method 'save'`

`face.crop(…)?.save(…)` parses as optional chaining (`?.`), not as `?`
followed by `.save`. On an error it calls `.save` on the `[nil, error]` pair.
Write it in two statements:

```fogu
const img = face.crop("photo.jpg")?
img.save("face.png")?
```

### `face: no face found in the image`

`embedding`, `crop`, `compare`, `db.add` and `db.identify` with an image
need a face. Faces smaller than about 40 px, strongly turned or upside down
are not found: upscale small images with `fogu:image` (`img.resize(…)`) or
lower `threshold`. You can also pass a box of your own
(`face.embedding(img, { x, y, width, height })`).

### The native library is not found

The first call stops the program with the list of paths it tried. Packages
installed with `fogu add face` and the checkout in `libs/face` ship a built
library. From source, run `cargo build --release` in `native/`
([Building from source](#building-from-source)), or point `FOGU_FACE_LIB` at
the file. `face.load()` returns that failure as an error value instead;
`face.libraryPath()` tells which file was loaded.

### The first recognition call is slow or fails offline

It downloads the 38 MB model once. Offline, copy
`face_recognition_sface_2021dec.onnx` to `~/.fogu/models/`, or set
`FOGU_FACE_MODEL`, or call `face.useModel(path)`.

### A wrong person is identified

Raise the threshold (`face.db({ threshold: 0.5 })`,
`compare(a, b, { threshold: 0.5 })`), enroll several photos per person, and use
sharp, frontal photos. See [Limitations](#limitations).

## Limitations

- **Detection**: SeetaFace frontal detector. It finds upright, roughly
  frontal faces of about 40 px and up (the detector window; it does not
  upscale, so enlarge small images first); profiles, strong tilts and heavy
  occlusion are missed. It returns boxes only, with no landmarks (eyes, nose,
  mouth). Photos larger than 1200 px are scaled down before detection (the
  boxes are given in the original pixels). `score` is the detector's raw
  confidence (not a probability); `threshold` (default 2.0) drops lower
  scores.
- **`minSize` has no effect** with the bundled rustface 0.1.7 (the line that
  uses it is commented out upstream; values below 20 are raised to 20). It is accepted for
  compatibility; filter by `f.width` instead (example 2).
- **Recognition**: SFace (OpenCV Zoo, 2021) on a square crop resized to
  112×112. Faces are **not aligned** by eye positions as in the original
  SFace pipeline, so similarities are lower and noisier than published
  results: they change with the crop, the pose, the lighting and even JPEG
  re-compression (in testing, re-encoding `einstein-2.jpg` as JPEG lowered
  its similarity to `einstein.jpg` from 0.85 to 0.58).
- **Thresholds**: `face.threshold` (0.363) is SFace's published cosine
  threshold for aligned faces. On the sample photos (old, small, black and
  white), look-alikes of other people reach 0.40–0.45, while true matches
  are 0.60–0.85, so the examples use 0.5. Measure a few same/different pairs
  of your own photos and pick the threshold between them. Enrolling several
  photos per person helps more than any threshold.
- **Not for security decisions**: there is no liveness or spoofing check; a
  photo of a photo matches. Treat results as suggestions.
- **Speed**: CPU only. Detection of a 1200×818 photo takes about 0.7 s; the
  first embedding loads the ONNX model (once per process). Model downloads
  block the program.
- **Privacy**: embeddings identify people. Store galleries and
  `embeddings.json` files like any personal data.
- **No video or camera input**: pass frames as files or buffers.

## Building from source

The package ships the Fogu code (`main.fg`, `_objects.fg`, `_native.fg`), the
native Rust core (`native/`, a `cdylib` on `rustface`, `tract-onnx` and
`image`, reached only through `fogu:ffi` with a small JSON-based C ABI) and
the detector model, embedded in the native library (1.2 MB).

You need Rust (stable, edition 2024). Nothing else: no C library, no OpenSSL
(the model download uses rustls).

```sh
cd libs/face/native
cargo build --release
```

The library lands in `native/target/release/`. Check that everything works:

```sh
cd libs/face
fogu tests/run.fg        # output tests (expected output = the old fogu:face module)
fogu test                # handle lifetime tests (tests/handles.test.fg)
cd native && cargo test  # the C API
```

`tests/recognition.fg` needs the recognition model, so `run.fg` skips it unless
`FOGU_FACE_RECOGNITION=1` is set (the model is then downloaded once, or taken
from `FOGU_FACE_MODEL`). Nothing else needs a network or a camera.

### Platforms

The crate is plain Rust with three `extern "C"` exports and no platform code,
so it builds wherever Rust does. The Fogu side picks the file name from
`Fogu.os` / `ffi.suffix`:

| OS | File | Note |
| --- | --- | --- |
| Linux | `libfogu_face.so` | |
| macOS | `libfogu_face.dylib` | |
| Windows | `fogu_face.dll` | no `lib` prefix |

Cross-compiling (install the target with `rustup target add …`; `ring`, used
by rustls for the model download, needs a C compiler for the target, e.g.
`mingw-w64` for Windows):

```sh
cargo build --release --target x86_64-pc-windows-gnu      # → target/x86_64-pc-windows-gnu/release/fogu_face.dll
cargo build --release --target aarch64-unknown-linux-gnu  # → target/aarch64-unknown-linux-gnu/release/libfogu_face.so
cargo build --release --target aarch64-apple-darwin       # on a Mac (or with osxcross)
```

A cross-compiled file is not in `target/release/`; copy it to `native/lib/`
(also searched, see below) or point `FOGU_FACE_LIB` at it.

### Where the native library is looked for

A Fogu module cannot know its own folder, so `_native.fg` tries these paths in
order (the first existing file is opened, on the first call):

1. `face.setLibrary(path)`, called by the program (a file or a folder);
2. `$FOGU_FACE_LIB`, a file or the folder that holds it;
3. relative to the main program's project root (`Fogu.asset`, i.e. the nearest
   `fogu.json` of the program being run), for the library itself (`.`),
   a checkout in `libs/face/` and a vendored `fogu_modules/face/`:
   `<base>/native/target/release/<file>` and `<base>/native/lib/<file>`;
4. `$FOGU_LIBS/face/native/{target/release,lib}/<file>`;
5. `$FOGU_HOME/libs/face/native/{target/release,lib}/<file>`
   (`$FOGU_HOME` defaults to `~/.fogu`);
6. `$FOGU_HOME/fogu_modules/face@*/native/target/release/<file>`
   (packages installed by `fogu add`).

If none exists, the first call stops the program with a message that lists the
paths and says to run `cargo build --release` in `native/`.

## Differences from the old `fogu:face` module

This library replaces the `fogu:face` module that used to be built into the
Fogu binary. Algorithms, models, options, results and error messages are the
same apart from the points below: the stdlib example and the old module's
outputs are reproduced byte-for-byte by `tests/run.fg`.

| Old | Now | Why |
| --- | --- | --- |
| `import face from "fogu:face"` | `import face from "face"` | external library |
| `face.embed(image, face?)` | `face.embedding(image, face?)` | `embed` is a Fogu keyword (struct composition) and cannot name an export |
| images: a path or a `fogu:image` Image | also a `buffer` of encoded bytes | images cross `fogu:ffi` as bytes; an Image is sent as PNG |
| `face.crop` returned the Image directly from native memory | the same Image, re-decoded from a PNG (`image.decode`) | the library cannot create `fogu:image` objects; pixels are identical. `cropBytes` returns the encoded bytes |
| `print(db)` showed `<native object FaceDb>` | `print(db.toString())` → `<FaceDb size=1 threshold=0.363>` | Fogu structs print as `FaceDb{…}`; there is no display hook |
| `typeof(db)` was `object` | `struct` | the wrapper is a Fogu struct |
| `db.names`, `db.size` were computed on read | fields, refreshed by every `add`/`remove`/`load` | no computed getters; the result is the same |
| databases were freed automatically | `db.free()` / `face.freeAll()` | handles are not garbage-collected (no finalizers) |
| the model download ran off the Fogu thread (`rt::offload`, other tasks kept running) | it blocks the program while it downloads | an ffi call cannot yield to the Fogu scheduler; call `face.download()` at start-up |
| download timeout fixed at 600 s, with reqwest/native-tls | 30 s connect, 600 s total, configurable (`download({ timeout })`, `$FOGU_FACE_TIMEOUT`); ureq + rustls | an explicit timeout; no OpenSSL to install or cross-compile |
| programming errors stopped the program with `error: …` | the same message, prefixed `panic:` | a Fogu library stops a program with `panic` |
| `face.embed(img, nil)` stopped the program | `nil` means "the largest face" | consistent with `crop` |

The detector model is parsed once per process (the old module parsed it on
every call); results are identical.

## Performance

Every call crosses the ffi boundary with its arguments and result encoded as
JSON: about **21 µs** per call (measured with `face.compare` on two short
embeddings), negligible next to the work. Measured on the 1200 × 818 test
photo (28 faces, release build):

| | old `fogu:face` | `face` library |
| --- | --- | --- |
| `detect(path)` (first call) | 0.76 s | 0.65–0.90 s |
| `detect(fogu:image Image)` | 0.75 s | 0.74 s (includes the PNG encoding) |
| `detect(buffer)` | — (not accepted) | 0.65 s |
| `crop(Image)` | | 0.76 s (detection + PNG round trip of the crop) |

## C API

`native/include/fogu_face.h`:

```c
const char *ffc_call(const char *request_json);  /* {"op": "face.detect", "args": [...]} → {"ok": …} | {"err": "…"} | {"fatal": "…"} */
void        ffc_release(uint64_t handle);         /* frees one face database */
uint64_t    ffc_count(void);                      /* live native objects */
```

Images travel as a path string or `{"$b64": "<base64 of the encoded file>"}`;
face databases as `{"$h": id, "$t": "facedb", "size", "names", "threshold"}`.
The string returned by `ffc_call` belongs to the library (a thread-local
buffer, valid until the next call on that thread): callers never free it.
Panics are caught and returned as `fatal`. `err` is an operational failure
(Fogu returns an `error` value), `fatal` a programming error (Fogu stops the
program). Operation names: `face.*`, `db.*`, `handle.*` (see the header).

## Layout

```
face/
  fogu.json  main.fg
  _objects.fg     FaceDb wrapper, JSON/image encoding and decoding
  _native.fg      library lookup and the fogu:ffi calls
  native/         Rust crate fogu_face (cdylib) + include/fogu_face.h
    models/       seeta_fd_frontal_v1.0.bin (embedded) + its license
  examples/       01-detect.fg … 09-embeddings.fg (run from that folder)
    data/         sample photos (group.jpg, einstein-2.jpg, langevin.jpg, known/*.jpg)
  tests/          *.fg + *.out (expected output of the old module), handles.test.fg, run.fg
    fixtures/     solvay.jpg
```

## Licenses and origin of the data

- The library: MIT © 2026 Edmilson Soares — see [LICENSE](LICENSE).
- `native/models/seeta_fd_frontal_v1.0.bin`: the SeetaFace frontal face
  detector from [SeetaFaceEngine](https://github.com/seetaface/SeetaFaceEngine)
  (VIPL group, ICT, Chinese Academy of Sciences), BSD 2-Clause — see
  [native/models/LICENSE-SeetaFace.txt](native/models/LICENSE-SeetaFace.txt).
  It is byte-identical to the copy shipped with the rustface crate (0.1.7,
  BSD 2-Clause) and to the one the old module embedded.
- The SFace recognition model (downloaded, not shipped):
  [OpenCV Zoo `face_recognition_sface`](https://github.com/opencv/opencv_zoo/tree/main/models/face_recognition_sface),
  Apache-2.0.
- `tests/fixtures/solvay.jpg`: the 1927 Solvay Conference photograph by
  Benjamin Couprie (public domain), the `test.png` of the rustface crate,
  resized to 1200 px and saved as JPEG.
- `examples/data/*.jpg`: cut from `tests/fixtures/solvay.jpg` (public
  domain) after removing the red detection boxes drawn on the rustface copy
  and converting it to grayscale; the portraits are resized to 200–240 px and
  `einstein-2.jpg` is mirrored with lower brightness and higher contrast.
