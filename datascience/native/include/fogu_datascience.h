/*
 * fogu_datascience.h — C ABI of the native core of the Fogu `datascience`
 * library (arrays, data frames, machine learning).
 *
 * Built by `cargo build --release` in libs/datascience/native as:
 *   Linux    target/release/libfogu_datascience.so
 *   macOS    target/release/libfogu_datascience.dylib
 *   Windows  target/release/fogu_datascience.dll   (no "lib" prefix)
 *
 * The ABI is deliberately tiny so that fogu:ffi (at most 4 mixed or 8 integer
 * arguments per call) can reach every operation through one JSON entry point.
 *
 * Requests:   {"op": "<area>.<name>", "args": [ ... ]}
 *   areas:    np.*      module functions of datascience/array  (np.array, np.zeros, …)
 *             array.*   methods of an array; args[0] is the array handle
 *             df.*      module functions of datascience/dataframe (df.from, df.concat, …)
 *             frame.*   methods of a data frame; args[0] is the frame handle
 *             ml.*      module functions of datascience/ml (ml.train, ml.split, …)
 *             model.*   methods of a model; args[0] is the model handle
 *             scaler.*  methods of a scaler; args[0] is the scaler handle
 *             handle.*  release(h) · count() · releaseAll() · version()
 *
 * Responses:  {"ok": <value>}       success
 *             {"err": "<message>"}  operational error (Fogu: an `error` value)
 *             {"fatal": "<message>"} programming error (Fogu: stops the program)
 *             plus "s": 1 when <value> contains special floats (see below).
 *
 * Native objects stay inside the library and travel as handles:
 *   {"$h": <id>, "$t": "array" | "frame" | "model" | "scaler", ...fields}
 * (the response adds the fields the Fogu wrappers keep: shape/ndim/size,
 * columns/rows, kind/features/classes, mean/std/min/max). In requests only
 * "$h" is read. Handles are not garbage-collected: release them with
 * fds_release (Fogu: `x.free()`).
 *
 * Floats JSON cannot hold travel as {"$f": "nan" | "inf" | "-inf"} both ways.
 *
 * Valid C89/C99/C++ on Windows, Linux and macOS; no export decoration is
 * needed by consumers.
 */
#ifndef FOGU_DATASCIENCE_H
#define FOGU_DATASCIENCE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Runs one request (a NUL-terminated UTF-8 JSON string) and returns the
 * response JSON. The returned string is owned by the library: it stays valid
 * until the next fds_call on the same thread and must NOT be freed.
 * Never returns NULL; a malformed request yields {"fatal": "..."}.
 */
const char *fds_call(const char *request_json);

/* Frees one native object. Unknown or already released handles are ignored. */
void fds_release(uint64_t handle);

/* Number of live native objects (for leak checks). */
uint64_t fds_count(void);

#ifdef __cplusplus
}
#endif

#endif /* FOGU_DATASCIENCE_H */
