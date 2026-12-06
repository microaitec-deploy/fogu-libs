/*
 * fogu_hardware.h — C ABI of the native core of the Fogu `hardware` library
 * (serial ports, Modbus TCP/RTU, raw USB, HDMI-CEC).
 *
 * Built by `cargo build --release` in libs/hardware/native as:
 *   Linux    target/release/libfogu_hardware.so
 *   macOS    target/release/libfogu_hardware.dylib
 *   Windows  target/release/fogu_hardware.dll   (no "lib" prefix)
 *
 * The ABI is deliberately tiny so that fogu:ffi (at most 4 mixed or 8 integer
 * arguments per call) can reach every operation through one JSON entry point.
 *
 * Requests:   {"op": "<area>.<name>", "args": [ ... ], "wait": <ms, optional>}
 *   areas:    serial.*     list() · open(path, opts) · pair()
 *             port.*       methods of a serial port; args[0] is the port handle
 *                          (write read readText readLine readUntil flush
 *                           available clear setRts setDtr setBaud signals)
 *             modbus.*     connect(addr, opts) · rtu(port, opts) · server(addr, opts)
 *                          rtuServer(port, opts) · toFloat toInt32 toUint32 toInt16
 *                          fromFloat fromInt32
 *             client.*     Modbus client methods; args[0] the client handle,
 *                          args[1] the unit id (0..255), then the method's
 *                          arguments (readCoils readDiscrete readHolding
 *                          readInputs writeCoil writeCoils writeRegister writeRegisters)
 *             server.*     Modbus server methods; args[0] the server handle
 *                          (setHolding setInputs setCoils setDiscrete getHolding
 *                           getInputs getCoils getDiscrete changes)
 *             usb.*        list() · open({vid, pid, serial} | vid, pid)
 *             device.*     claim endpoints reset; args[0] the device handle
 *             interface.*  controlIn controlOut bulkIn bulkOut interruptIn
 *                          interruptOut setAlt; args[0] the interface handle
 *             hdmi.*       open(device, opts) · devices() · keys()
 *             cec.*        on standby off activeSource inactiveSource setInput
 *                          volumeUp volumeDown mute key powerStatus osdName vendor
 *                          physicalAddressOf scan send receive; args[0] the adapter
 *             handle.*     release(h) · count() · releaseAll() · version()
 *             job.wait     args [job id, ms] (see "wait" below)
 *
 * Responses:  {"ok": <value>}        success
 *             {"err": "<message>"}   operational error (Fogu: an `error` value):
 *                                    I/O failures, timeouts, Modbus exceptions,
 *                                    a closed port/client/device
 *             {"fatal": "<message>"} programming error (Fogu: stops the program):
 *                                    bad arguments or options, malformed request
 *             {"job": <id>}          only with "wait": still running (see below)
 *             plus "s": 1 when <value> contains buffers or special floats.
 *
 * Values:     buffers   {"$b": "<hex>"}           (both ways)
 *             floats    {"$f": "nan" | "inf" | "-inf"} when JSON cannot hold them
 *             durations {"$d": <nanoseconds>} in requests (a plain int is milliseconds)
 *             handles   {"$h": <id>, "$t": "port" | "client" | "server" |
 *                        "device" | "interface" | "cec", ...fields}
 *                       (in requests only "$h" is read)
 *
 * Blocking operations: device I/O blocks the calling thread (up to the
 * operation's timeout). With "wait": ms the operation runs on a worker thread
 * of the library instead; the call returns its response if it finishes within
 * ms, otherwise {"job": id}, and {"op": "job.wait", "args": [id, ms]} waits
 * again (same answers). Every started job must be waited for until it
 * answers. Servers (Modbus TCP/RTU) always answer on their own threads.
 *
 * Handles are not garbage-collected: release them with fhw_release, which
 * also closes the port, connection, server, device or CEC adapter (an
 * operation still running on another thread finishes first). A Modbus RTU
 * client or server keeps its serial port open until it is released too.
 *
 * Thread safety: every function may be called from any thread. The string
 * returned by fhw_call belongs to the library (a per-thread buffer).
 *
 * Valid C89/C99/C++ on Windows, Linux and macOS; no export decoration is
 * needed by consumers.
 */
#ifndef FOGU_HARDWARE_H
#define FOGU_HARDWARE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Runs one request (a NUL-terminated UTF-8 JSON string) and returns the
 * response JSON. The returned string is owned by the library: it stays valid
 * until the next fhw_call on the same thread and must NOT be freed.
 * Never returns NULL; a malformed request yields {"fatal": "..."}.
 */
const char *fhw_call(const char *request_json);

/* Releases (closes) one native object. Unknown or released handles are ignored. */
void fhw_release(uint64_t handle);

/* Number of live native objects (for leak checks). */
uint64_t fhw_count(void);

#ifdef __cplusplus
}
#endif

#endif /* FOGU_HARDWARE_H */
