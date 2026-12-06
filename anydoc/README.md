# anydoc

Turn documents into clean **GitHub-Flavored Markdown** from Fogu: Word
(`.doc` `.docx`), PowerPoint (`.ppt` `.pptx`), Excel (`.xls` `.xlsx` `.xlsb`),
OpenDocument (`.odt` `.odp` `.ods`), RTF, EPUB, CSV and text PDFs. Use it when
a program has to *read* office documents: indexing a shared drive, feeding
files to an LLM or a search engine, turning uploads into text, archiving
reports as Markdown, or pulling the images out of a `.docx`. It wraps the Rust
crate [anydoc](https://crates.io/crates/anydoc) by Firecrawl (MIT, pinned to
**0.2.4**) — pure Rust, no office suite or C library needed.

## Quick start

```sh
fogu add anydoc
```

```fogu
import anydoc from "anydoc"

// a file: Word, PowerPoint, Excel, OpenDocument, RTF, EPUB, PDF, CSV…
const md = anydoc.convert("examples/data/slides.pptx")?
print(md)

// or a document already in memory
print(anydoc.convertBytes("name,qty\nApples,3\n", "csv")?)
```

Output:

```text
## Slide one

The first point

## Slide two

The second point

| name | qty |
| --- | --- |
| Apples | 3 |
```

Failures (missing file, corrupt or encrypted document, scanned PDF) are
`error` values: use `const [md, err] = anydoc.convert(path)` when the program
must go on, and read `err.cause.message` (see [Errors](#errors)).

## Examples

Every example is a runnable file in `examples/`, using the tiny documents in
`examples/data/`. Run them from the library folder:

```sh
cd libs/anydoc            # or the installed package folder
fogu examples/01-convert-file.fg
```

All outputs below are real. Temporary output goes to the system temp folder
and is removed at the end.

### 1. Convert one file

The basic call: a path in, Markdown out; headings, bold, tables survive.
File: `examples/01-convert-file.fg`

```fogu
import anydoc from "anydoc"

let file = "examples/data/report.docx"
if len(Fogu.args) > 0 {
    file = Fogu.args[0]
}
const md = anydoc.convert(file)?
print(md)
```

```text
# Quarterly report

Sales grew **12%** this quarter.

| Region | Total |
| --- | --- |
| North | 120 |

green dot
```

(`green dot` is the alt text of the image in the document; see example 4 to
get the image itself.)

### 2. Convert a whole folder

Write one `.md` per document and keep going when one file is broken.
File: `examples/02-convert-folder.fg` (`fogu examples/02-convert-folder.fg [folder] [out-folder]`)

```fogu
import anydoc from "anydoc"
import fs from "fogu:fs"
import path from "fogu:path"

// argument i, or `fallback` when it was not given
fn arg(i, fallback) {
    if len(Fogu.args) > i {
        return Fogu.args[i]
    }
    return fallback
}

const src = arg(0, "examples/data")
const keep = len(Fogu.args) > 1
const out = arg(1, path.join(fs.tempDir(), "anydoc-02"))
fs.mkdir(out)?

let ok = 0
let failed = 0
for name in fs.list(src)? {
    const file = path.join(src, name)
    if !fs.isFile(file) || !anydoc.supported(name) {
        continue
    }
    const [md, err] = anydoc.convert(file)
    if err != nil {
        print(`FAIL ${name} [${err.cause.message}]`)
        failed += 1
        continue
    }
    fs.writeText(path.join(out, path.stem(name) + ".md"), md)?
    print(`ok   ${name} -> ${path.stem(name)}.md (${len(md)} chars)`)
    ok += 1
}
print(`${ok} converted, ${failed} failed`)
if !keep {
    fs.removeAll(out)?
}
```

```text
ok   book.epub -> book.md (64 chars)
FAIL broken.docx [malformed]
ok   fruit.xlsx -> fruit.md (62 chars)
ok   hello.pdf -> hello.md (33 chars)
ok   letter.rtf -> letter.md (57 chars)
ok   notes.odt -> notes.md (73 chars)
ok   prices.csv -> prices.md (87 chars)
ok   report.docx -> report.md (114 chars)
ok   slides.pptx -> slides.md (62 chars)
8 converted, 1 failed
```

A complete command-line tool doing the same (name clashes, `--assets`, exit
code) is `examples/to-markdown.fg`:

```sh
fogu examples/to-markdown.fg examples/data examples/out --assets
```

```text
ok   book.epub -> examples/out/book.md (64 chars)
FAIL broken.docx: anydoc: examples/data/broken.docx: malformed document: unparseable xml: syntax error: tag not closed: `>` not found before end of input [malformed]
ok   fruit.xlsx -> examples/out/fruit.md (62 chars)
ok   hello.pdf -> examples/out/hello.md (33 chars)
ok   letter.rtf -> examples/out/letter.md (57 chars)
ok   notes.odt -> examples/out/notes.md (73 chars)
ok   prices.csv -> examples/out/prices.md (87 chars)
ok   report.docx -> examples/out/report.md (114 chars + 1 assets)
ok   slides.pptx -> examples/out/slides.md (62 chars)
8 converted, 1 failed, 0 skipped
```

### 3. Convert bytes: a download or a string

Documents you fetched over HTTP, read from a zip or a database never need a
temporary file. File: `examples/03-from-bytes.fg`
(`fogu examples/03-from-bytes.fg [url]` — with a URL it needs network; without
one it serves `examples/data` on `127.0.0.1` with `fogu:web` and downloads from
there, which is the run shown below).

```fogu
import anydoc from "anydoc"
import http from "fogu:http"
import web from "fogu:web"

let url = ""
if len(Fogu.args) > 0 {
    url = Fogu.args[0]
} else {
    const app = web.app()
    app.static("/files", "examples/data")
    app.listen(18731)?
    url = "http://127.0.0.1:18731/files/slides.pptx"
}

// 1. bytes from HTTP: the content says the format, `filename` is a fallback
const res = http.get(url)?
if !res.ok {
    print("download failed:", res.status)
    Fogu.exit(1)
}
const data = res.bytes()
print(typeof(data), len(data), "bytes, format:", anydoc.detectBytes(data))
print(anydoc.convertBytes(data, { filename: "download.pptx" })?)

// 2. text you already have: CSV has no signature, so name the format
const csv = "city,temp\nLisbon,21\nOslo,9\n"
print(anydoc.convertBytes(csv, "csv")?)
Fogu.exit(0)
```

```text
[http] server listening on http://127.0.0.1:18731
buffer 2195 bytes, format: pptx
## Slide one

The first point

## Slide two

The second point

| city | temp |
| --- | --- |
| Lisbon | 21 |
| Oslo | 9 |
```

A document inside an archive works the same way:
`anydoc.convertBytes(zip.read("docs.zip", "report.docx", { bytes: true })?)`.

### 4. Extract the images

The Markdown only has an image's alt text; `extract` also returns the image
bytes, or writes them to a folder. File: `examples/04-extract-images.fg`

```fogu
import anydoc from "anydoc"
import fs from "fogu:fs"
import path from "fogu:path"

// in memory: each asset carries its bytes in `data`
const doc = anydoc.extract("examples/data/report.docx")?
print("format:", doc.format)
for a in doc.assets {
    print(`asset ${a.id}: ${a.mediaType}, ${a.size} bytes, from ${a.origin}, png? ${a.data.slice(1, 4).text() == "PNG"}`)
}

// on disk: written as <dir>/<stem>-<id>.<ext>, `path` instead of `data`
const dir = path.join(fs.tempDir(), "anydoc-04")
const saved = anydoc.extract("examples/data/report.docx", { assetsDir: dir })?
for a in saved.assets {
    print("written:", path.basename(a.path), fs.isFile(a.path))
}
fs.removeAll(dir)?

// Markdown only, skip the assets
print(len(anydoc.extract("examples/data/report.docx", { assets: false })?.assets), "assets")
```

```text
format: docx
asset 0: image/png, 69 bytes, from word/media/dot.png, png? true
written: report-0.png true
0 assets
```

### 5. Detect the format

Filter files by name without opening them, or check what a file really is
from its content. File: `examples/05-detect-format.fg`

```fogu
import anydoc from "anydoc"
import fs from "fogu:fs"
import path from "fogu:path"

for name in ["report.docx", "Slides.PPTM", "budget.xls", "notes.txt", "README.md"] {
    print(name, "->", anydoc.formatOf(name), anydoc.supported(name))
}

// a .docx renamed to .bin is still recognized from its content
const tmp = path.join(fs.tempDir(), "anydoc-05.bin")
fs.copy("examples/data/report.docx", tmp)?
print("by name:", anydoc.formatOf(tmp), "by content:", anydoc.detect(tmp)?)
print(anydoc.convert(tmp)?.lines()[0])
fs.remove(tmp)?

print(len(anydoc.formats()), "extensions:", anydoc.formats().join(" "))
```

```text
report.docx -> docx true
Slides.PPTM -> pptx true
budget.xls -> excel true
notes.txt -> nil false
README.md -> nil false
by name: nil by content: docx
# Quarterly report
21 extensions: doc docx docm odt rtf epub pdf ppt pps pot pptx pptm ppsx ppsm odp xlsx xlsm xlsb xls ods csv
```

### 6. Handle errors

Every operational failure is an `error` value whose `cause.message` is a code, so a
program can tell "corrupt" from "needs OCR" from "password-protected".
File: `examples/06-errors.fg`

```fogu
import anydoc from "anydoc"

fn describe(file) {
    const [md, err] = anydoc.convert(file)
    if err == nil {
        return `ok (${len(md)} chars)`
    }
    return match err.cause.message {
        "io" => "cannot read the file"
        "unsupported" => "not a document anydoc knows"
        "malformed" => "corrupt document"
        "encrypted" => "password-protected: ask for an unlocked copy"
        "needsOcr" => `scanned PDF: ${err.message}`
        "resourceLimit" => "too large or too deeply nested"
        _ => `failed: ${err.message}`
    }
}

for file in ["examples/data/letter.rtf", "examples/data/missing.docx", "examples/data/broken.docx", "examples/03-from-bytes.fg"] {
    print(file, "->", describe(file))
}

// bytes with no signature and no hint
const [_md, err] = anydoc.convertBytes("just some text")
print(err.cause.message, "|", err.message)
```

```text
examples/data/letter.rtf -> ok (57 chars)
examples/data/missing.docx -> cannot read the file
examples/data/broken.docx -> corrupt document
examples/03-from-bytes.fg -> not a document anydoc knows
unsupported | anydoc: <bytes>: unrecognized content: name the format ({ format: "csv" }) or the file name
```

The sample data has no encrypted or scanned files, so the `encrypted` and
`needsOcr` branches are not exercised in this run.

### 7. Convert many files at once

Start one `fg` task per document: each conversion runs on its own native
worker thread, so they overlap and the program stays responsive.
File: `examples/07-batch-tasks.fg`

```fogu
import anydoc from "anydoc"
import fs from "fogu:fs"
import path from "fogu:path"

const dir = "examples/data"
const files = fs.list(dir)?.filter((n) => anydoc.supported(n))
const results = chan(len(files))
for name in files {
    fg fn(n) {
        const [md, err] = anydoc.convert(path.join(dir, n))
        results <- { name: n, md: md, err: err }
    }(name)
}

// collect in completion order, report in name order
const byName = {}
for i in 0..len(files) {
    const r = <-results
    byName[r.name] = r
}
let words = 0
for name in files {
    const r = byName[name]
    if r.err != nil {
        print(`${r.name}: ${r.err.cause.message}`)
        continue
    }
    const n = len(r.md.split(" ").filter((w) => w != "" && w != "|" && w != "---"))
    words += n
    print(`${r.name}: ${n} words`)
}
print("total words:", words, "pending:", anydoc.pending())
```

```text
book.epub: 11 words
broken.docx: malformed
fruit.xlsx: 10 words
hello.pdf: 7 words
letter.rtf: 7 words
notes.odt: 10 words
prices.csv: 13 words
report.docx: 15 words
slides.pptx: 9 words
total words: 82 pending: 0
```

(The word count is a rough split on spaces, for illustration.)

### 8. Chunk documents for an LLM or a search index

Markdown keeps the headings, so splitting at `#` lines gives titled chunks:
good units for embeddings, RAG prompts or, as here, a keyword index.
File: `examples/08-search-index.fg` (`fogu examples/08-search-index.fg [word]`)

```fogu
import anydoc from "anydoc"
import fs from "fogu:fs"
import path from "fogu:path"

// chunks(md, source) → [{ source, title, text }]
fn chunks(md, source) {
    const out = []
    let title = path.basename(source)
    let body = []
    fn flush() {
        const text = body.join("\n").trim()
        if text != "" {
            out.push({ source: source, title: title, text: text })
        }
        body = []
    }
    for line in md.lines() {
        if line.starts_with("#") {
            flush()
            title = line.replace("#", "").trim()
        } else {
            body.push(line)
        }
    }
    flush()
    return out
}

const all = []
const dir = "examples/data"
for name in fs.list(dir)? {
    if !anydoc.supported(name) {
        continue
    }
    const [md, err] = anydoc.convert(path.join(dir, name))
    if err != nil {
        continue                      // skip what cannot be read
    }
    for c in chunks(md, name) {
        all.push(c)
    }
}
print(len(all), "chunks from", len(fs.list(dir)?), "files")

// keyword index: lower-case word -> chunk numbers
const index = {}
for i, c in all {
    for w in (c.title + " " + c.text).replace("\n", " ").lower().split(" ") {
        const word = w.trim().replace("*", "").replace(".", "").replace(",", "")
        if len(word) < 3 {
            continue
        }
        const hits = index[word] ?? []
        if !hits.contains(i) {
            hits.push(i)
        }
        index[word] = hits
    }
}

let query = "second"
if len(Fogu.args) > 0 {
    query = Fogu.args[0].lower()
}
for i in index[query] ?? [] {
    const c = all[i]
    const line = c.text.lines().find((l) => l.lower().contains(query)) ?? c.title
    print(`- ${c.source} > ${c.title}: ${line}`)
}
```

```text
9 chunks from 9 files
- hello.pdf > hello.pdf: Hello PDF A second line of text.
- letter.rtf > letter.rtf: Second paragraph.
- notes.odt > Hello from ODT: - second item
- slides.pptx > Slide two: The second point
```

With `fogu examples/08-search-index.fg apples`:

```text
9 chunks from 9 files
- fruit.xlsx > fruit.xlsx: | Apples | 3 |
- prices.csv > prices.csv: | Apples | 3 | 1.25 |
```

To send a chunk to a model, put `c.title` and `c.text` into the prompt (for
example with `fogu:ai`); each chunk is small and says where it came from.

## Formats

The format is read from the **content** (PDF header, RTF open group, OLE
stream names, ZIP package mimetype/content types), so mislabeled files still
convert; the extension is the fallback. CSV carries no signature: it is named
by its extension, a `format`, or a `filename`.

| Format name (`detect`) | Extensions | Kind |
| --- | --- | --- |
| `doc` | `.doc` | Word 97-2003 (binary) |
| `docx` | `.docx` `.docm` | Word (OOXML, Transitional and Strict) |
| `odt` | `.odt` | OpenDocument text |
| `rtf` | `.rtf` | Rich Text Format |
| `epub` | `.epub` | EPUB 2 and 3 |
| `pdf` | `.pdf` | text PDFs (no OCR) |
| `ppt` | `.ppt` `.pps` `.pot` | PowerPoint 97-2003 (binary) |
| `pptx` | `.pptx` `.pptm` `.ppsx` `.ppsm` | PowerPoint (OOXML) |
| `odp` | `.odp` | OpenDocument presentation |
| `excel` | `.xlsx` `.xlsm` `.xlsb` `.xls` | Excel workbooks |
| `ods` | `.ods` | OpenDocument spreadsheet |
| `csv` | `.csv` | delimiter-separated text |

The output keeps headings (with levels), bold/italic/strikethrough, links,
lists (nested, numbered, task lists), tables (merged cells, header rows),
block quotes, footnotes/endnotes, speaker notes, code, and equations as LaTeX
(`$…$`, `$$`). Slides become `##` sections; each sheet becomes a table.

## API reference

```fogu
import anydoc from "anydoc"
```

### Converting

| Function | Returns | Notes |
| --- | --- | --- |
| `convert(path, { format }?)` | str · error | Markdown of a file. `format` forces a parser: a format name or any extension (`"csv"`, `".xlsm"`, `"excel"`). |
| `convertBytes(data, hint?)` | str · error | A document in memory: a `buffer` (or a str holding its text). `hint` is a format (`"csv"`) or `{ format, filename }`; without one the format comes from the content. |
| `extract(path, opts?)` | `{ markdown, format, assets }` · error | Markdown plus the embedded assets. `opts`: `format`, `assets = true` (false: none), `assetsDir` (write them there). |
| `extractBytes(data, hint?)` | same · error | `hint`: a format or `{ format, filename, assets, assetsDir }`. |

An **asset** is `{ id, mediaType, origin, size, data }` (`data` a buffer).
With `assetsDir` it is written to `<dir>/<stem>-<id>.<ext>` and the map has
`path` instead of `data`; the folder is only created when there is an asset.
In the Markdown an image appears as its alt text (images with an external URL
become Markdown images). PDFs have no assets.

### Formats and detection

| Function | Returns | Notes |
| --- | --- | --- |
| `detect(path)` | str \| nil · error | Format name from the content, then the extension; `nil` when unknown. |
| `detectBytes(data, filename?)` | str \| nil | Same, for bytes. |
| `formatOf(nameOrExt)` | str \| nil | From the name only, no I/O (`"a.PPTM"` → `"pptx"`). |
| `supported(path)` | bool | `formatOf(path) != nil`. |
| `formats()` | [str] | Every extension that converts. |
| `formatTable()` | [{ format, extensions }] | The table above. |

### Runtime and native library

| Function | Returns | Notes |
| --- | --- | --- |
| `setCooperative(on)` · `cooperative()` | nil · bool | How conversions wait (see below); default `true`. |
| `pending()` | int | Conversions running on worker threads not yet collected. |
| `load()` | true · error | Open the native library now; an `error` value instead of a stop when it is missing. |
| `libraryPath()` | str \| nil | Where the native library was loaded from. |
| `setLibrary(path)` | | Use this library file (or folder) before anything else. |
| `candidates()` | [str] | Where the library is looked for, in order. |
| `version` · `nativeVersion()` | str · `{ library, anydoc }` | |

### Errors

Operational failures are `error` values — never panics — and
`err.cause.message` says which:

| `err.cause.message` | When |
| --- | --- |
| `io` | the file cannot be read (missing, permission, a folder…) |
| `unsupported` | unknown format or unrecognized content (e.g. bytes with no hint), or a PDF with no extractable text |
| `malformed` | the document is structurally unusable (corrupt XML, broken container, wrong `format`) |
| `encrypted` | password-protected document |
| `needsOcr` | a PDF with scanned/image-only pages; `err.message` ends with them: `(pages 2, 5 of 7)` |
| `resourceLimit` | a fixed safety limit (decompression bomb, nesting depth, huge grids) |
| `missingPart` | a part required for any output is absent |
| `panic` | a panic inside the converter, caught (`catch_unwind`) and returned with its message |

Programming errors — a non-str path, an options map with an unknown key — stop
the program, like the standard library does.

### Large documents and other `fg` tasks

`fogu:ffi` calls are synchronous: a native call blocks the interpreter thread
and every `fg` task with it. Most conversions take a few milliseconds, but a
large PDF or workbook can take seconds, so **every conversion runs on a native
worker thread** (64 MiB stack). The calling task waits for it in slices of
10 ms and calls `time.delay(1ms)` between slices, so the other tasks keep
running. A conversion that ends inside the first slice returns at once — the
cost is one thread start. Conversions in several tasks run in parallel on
separate threads (example 7).

`anydoc.setCooperative(false)` waits in one long native call instead (no
polling; every other task is frozen until the conversion ends).
`detect*`, `formats*` and `formatOf` run directly (they are cheap).

### Where the native library is looked for

A Fogu module cannot know its own folder, so `_native.fg` tries, in order (the
first existing file is opened on the first call):

1. `anydoc.setLibrary(path)` — a file or the folder that holds it;
2. `$FOGU_ANYDOC_LIB` — a file or folder;
3. relative to the main program's project root (`Fogu.asset`): the library
   itself (`.`), a checkout in `libs/anydoc/`, a vendored `fogu_modules/anydoc/` —
   `<base>/native/target/release/<file>` and `<base>/native/lib/<file>`;
4. `$FOGU_LIBS/anydoc/native/{target/release,lib}/<file>`;
5. `$FOGU_HOME/libs/anydoc/native/{target/release,lib}/<file>`;
6. `$FOGU_HOME/fogu_modules/anydoc@*/native/{lib,target/release}/<file>`
   (packages installed by `fogu add`; `$FOGU_HOME` defaults to `~/.fogu`).

`<file>` is `libfogu_anydoc.so` (Linux), `libfogu_anydoc.dylib` (macOS) or
`fogu_anydoc.dll` (Windows).

## Install and build

```sh
fogu add anydoc
```

The package carries prebuilt native libraries for Linux x64 and Windows x64 in
`native/lib/`, so no Rust toolchain is needed. On other platforms (or from a
checkout), build it:

```sh
cd libs/anydoc/native
cargo build --release                                   # Linux / macOS / Windows (native)
cargo build --release --target x86_64-pc-windows-gnu    # Windows DLL from Linux (mingw-w64)
```

No C compiler or system library is needed: anydoc and its PDF engine
(pdf-inspector) are pure Rust.

## Troubleshooting / FAQ

| Problem | Fix |
| --- | --- |
| The first call stops the program with a list of paths | The native library was not found. Build it (`cargo build --release` in `native/`), set `FOGU_ANYDOC_LIB` to the file or folder, or call `anydoc.setLibrary(path)`. Call `anydoc.load()` first to get an `error` value instead of a stop; `anydoc.candidates()` lists where it looks. |
| `unsupported … unrecognized content` from `convertBytes` | The bytes have no signature (CSV, plain text). Pass a hint: `convertBytes(data, "csv")` or `{ filename: "x.csv" }`. |
| `unsupported` for a PDF | The PDF has no extractable text. If it is a scan you get `needsOcr` instead; run an OCR tool first. |
| `malformed` | The file is corrupt, or a forced `format` does not match the content. Drop `format` and let detection decide. |
| `encrypted` | Password-protected documents are not supported; get an unlocked copy. |
| Images are missing from the Markdown | By design only the alt text is kept; use `extract` / `extractBytes` (example 4). |
| Other tasks freeze during a big conversion | You called `setCooperative(false)`; the default (`true`) keeps them running. |
| An unknown key in the options map stops the program | Options are checked strictly: only `format` (convert), `format`/`assets`/`assetsDir` (extract), `format`/`filename` (+`assets`/`assetsDir`) for bytes. |
| A PDF's lines come out joined or in an odd order | Layout analysis limit (see below); nothing to configure. |

## Limitations

- **No OCR**: scanned or image-only PDF pages fail with `needsOcr` (anydoc's
  choice: output missing pages never passes as complete). Run an OCR tool first.
- PDF text comes from pdf-inspector's layout analysis; lines of a simple page
  can be joined into one paragraph, and complex layouts (columns, forms) may
  come out in a different order.
- Images are not in the Markdown (only their alt text); get them with
  `extract`. Embedded objects come as raw payloads (`mediaType` tells what).
- No options beyond what anydoc 0.2.4 offers: no page ranges, no metadata
  (title/author), no output flavor other than GFM. The safety limits (128 MiB
  per archive entry, 512 MiB per archive, 4M table cells…) are fixed by anydoc.
- The whole document is read into memory (and a `buffer` passed to
  `convertBytes` travels hex-encoded through the JSON ABI: 2× its size for a
  moment).
- A conversion cannot be cancelled: a task that gives up leaves it running on
  its worker thread until it ends.
- Prebuilt binaries: Linux x64 and Windows x64. macOS and ARM need
  `cargo build --release` in `native/`.

## How it is built

- **Fogu code** (`main.fg`, `_native.fg`): the API, the library lookup and the
  cooperative waiting.
- **A native Rust core** (`native/`, a `cdylib` on `anydoc` + `serde_json`)
  that Fogu reaches **only through `fogu:ffi`**, with a small JSON C ABI:

```c
const char *fad_call(const char *request_json);  /* one operation, JSON in/out */
void        fad_release(uint64_t job);            /* drop a pending conversion */
uint64_t    fad_count(void);                      /* pending conversions */
```

Requests are `{"op": "convert", "args": [...], "wait": ms?}`; responses
`{"ok": v}`, `{"err": msg, "code": c}`, `{"fatal": msg}` or `{"job": id}`. See
`native/include/fogu_anydoc.h` for every operation.

```text
anydoc/
  fogu.json  main.fg  README.md  LICENSE
  _native.fg      library lookup and the fogu:ffi calls
  native/         Rust crate fogu_anydoc (cdylib) + include/fogu_anydoc.h
  examples/       01-…08-*.fg, to-markdown.fg, data/ (tiny sample documents)
  tests/          run.fg, formats.fg/.out, api.fg/.out, anydoc.test.fg,
                  fixtures/ (sample documents + make_fixtures.py)
```

## Tests

```sh
cd libs/anydoc
fogu tests/run.fg            # formats.fg/api.fg against their .out files + anydoc.test.fg (FOGU_BIN picks the binary)
cd native && cargo test --release   # the C ABI, errors, caught panics, jobs
```

The fixtures in `tests/fixtures/` (csv, docx with an image, odt, rtf, xlsx,
pptx, epub, pdf, and a corrupt docx) are tiny files written by hand from each
format's specification by `tests/fixtures/make_fixtures.py` (plain Python, no
office suite); they are committed. `examples/data/` holds renamed copies of
them.

## License

MIT © 2026 Edmilson Soares — see [LICENSE](LICENSE). The anydoc crate is MIT
© Firecrawl.
