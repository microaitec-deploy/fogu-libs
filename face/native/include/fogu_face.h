/*
 * fogu_face.h — C ABI of the native core of the Fogu `face` library
 * (face detection with SeetaFace, recognition with SFace).
 *
 * Built by `cargo build --release` in libs/face/native as:
 *   Linux    target/release/libfogu_face.so
 *   macOS    target/release/libfogu_face.dylib
 *   Windows  target/release/fogu_face.dll   (no "lib" prefix)
 *
 * The ABI is deliberately tiny so that fogu:ffi (at most 4 mixed or 8 integer
 * arguments per call) can reach every operation through one JSON entry point;
 * it is the same ABI as the `datascience` library (fds_*), with the prefix ffc_.
 *
 * Requests:   {"op": "<area>.<name>", "args": [ ... ]}
 *   areas:    face.*    module functions: detect crop embed embedAll compare
 *                       similarity db useModel download modelPath threshold
 *             db.*      methods of a face database; args[0] is its handle:
 *                       add identify remove save load state
 *             handle.*  release(h) · count() · releaseAll() · version()
 *
 * Images in requests:
 *   "path/to/photo.jpg"       a file, read by the library (relative to the
 *                             process working directory)
 *   {"$b64": "<base64>"}      the bytes of an encoded image (PNG, JPEG, WebP,
 *                             GIF, BMP, ICO, TIFF)
 * Faces are {"x", "y", "width", "height", "score"}; embeddings are lists of
 * numbers. face.crop answers {"$b64", "format", "width", "height"} (PNG unless
 * the options give {"format": "jpg" | "webp" | "bmp" | …}).
 *
 * Responses:  {"ok": <value>}        success
 *             {"err": "<message>"}   operational error (Fogu: an `error` value):
 *                                    unreadable image, no face found, model
 *                                    download or load failure, file errors
 *             {"fatal": "<message>"} programming error (Fogu: stops the program)
 *
 * Native objects stay inside the library and travel as handles:
 *   {"$h": <id>, "$t": "facedb", "size", "names", "threshold"}
 * In requests only "$h" is read. Handles are not garbage-collected: release
 * them with ffc_release (Fogu: `db.free()`).
 *
 * The recognition model (SFace, 38 MB) is downloaded on first use to
 * $FOGU_HOME/models (default ~/.fogu/models, %USERPROFILE%\.fogu\models on
 * Windows), unless FOGU_FACE_MODEL or face.useModel names a local file. The
 * download blocks the calling thread; its timeout is face.download's
 * {"timeout": seconds}, else $FOGU_FACE_TIMEOUT, else 600 s.
 *
 * Panics inside the library are caught and reported as {"fatal": ...}.
 * Valid C89/C99/C++ on Windows, Linux and macOS; no export decoration is
 * needed by consumers.
 */
#ifndef FOGU_FACE_H
#define FOGU_FACE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Runs one request (a NUL-terminated UTF-8 JSON string) and returns the
 * response JSON. The returned string is owned by the library: it stays valid
 * until the next ffc_call on the same thread and must NOT be freed.
 * Never returns NULL; a malformed request yields {"fatal": "..."}.
 */
const char *ffc_call(const char *request_json);

/* Frees one native object (a face database). Unknown or already released
 * handles are ignored. */
void ffc_release(uint64_t handle);

/* Number of live native objects (for leak checks). */
uint64_t ffc_count(void);

#ifdef __cplusplus
}
#endif

#endif /* FOGU_FACE_H */
