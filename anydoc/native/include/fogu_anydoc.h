/*
 * fogu_anydoc.h — C ABI of the native core of the Fogu `anydoc` library
 * (documents to GitHub-Flavored Markdown with the anydoc crate 0.2.4).
 *
 * Built by `cargo build --release` in libs/anydoc/native as:
 *   Linux    target/release/libfogu_anydoc.so
 *   macOS    target/release/libfogu_anydoc.dylib
 *   Windows  target/release/fogu_anydoc.dll   (no "lib" prefix)
 *
 * The ABI is deliberately tiny so fogu:ffi can reach every operation through
 * one JSON entry point.
 *
 * Requests:   {"op": "<name>", "args": [ ... ], "wait": <ms, optional>}
 *   convert       [path, {format}?]                       → str
 *   convertBytes  [data, format | {format, filename}?]    → str
 *   extract       [path, {format, assets, assetsDir}?]    → {markdown, format, assets}
 *   extractBytes  [data, format | {format, filename, assets, assetsDir}?]
 *   detect        [path]                                  → str | null
 *   detectBytes   [data, filename?]                       → str | null
 *   formats       []                                      → [extension]
 *   formatTable   []                                      → [{format, extensions}]
 *   formatOf      [name]                                  → str | null
 *   version       []                                      → {library, anydoc}
 *   pending       []                                      → int
 *   job.wait      [job, ms]                               → a response, or {"job": id}
 *
 *   data is {"$b": "<hex>"} (a buffer), a string (its UTF-8 bytes) or a list
 *   of byte ints. Asset bytes come back as {"$b": "<hex>"}, and such a
 *   response also carries "s": 1.
 *
 * Responses:  {"ok": value}
 *             {"err": "message", "code": "<code>", ...}   operational failure
 *                 codes: io unsupported malformed encrypted needsOcr
 *                        resourceLimit missingPart panic
 *                 needsOcr also has "pages": [int] and "pageCount": int
 *             {"fatal": "message"}                        programming error
 *             {"job": id}                                 still running (see wait)
 *
 * "wait": ms runs the operation on a worker thread (64 MiB stack) and returns
 * its response if it ends within ms, otherwise {"job": id}; poll it with
 * {"op": "job.wait", "args": [id, ms]}. Without "wait" it runs on the calling
 * thread. A panic inside anydoc is caught and answered as code "panic".
 */
#ifndef FOGU_ANYDOC_H
#define FOGU_ANYDOC_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Runs one JSON request. The result belongs to the library and stays valid
   until the next fad_call on the same thread (do not free it). */
const char *fad_call(const char *request_json);

/* Drops a pending conversion (its result is discarded when it ends). */
void fad_release(uint64_t job);

/* Conversions started with "wait" and not yet collected. */
uint64_t fad_count(void);

#ifdef __cplusplus
}
#endif

#endif /* FOGU_ANYDOC_H */
