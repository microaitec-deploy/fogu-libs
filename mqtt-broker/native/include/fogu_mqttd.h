/*
 * fogu_mqttd.h — C ABI of the native core of the Fogu `mqtt-broker` library
 * (an MQTT 3.1 / 3.1.1 / 5.0 broker with an inline client).
 *
 * Built by `cargo build --release` in libs/mqtt-broker/native as:
 *   Linux    target/release/libfogu_mqttd.so
 *   macOS    target/release/libfogu_mqttd.dylib
 *   Windows  target/release/fogu_mqttd.dll   (no "lib" prefix)
 *
 * The broker runs on the library's own tokio runtime (2 worker threads);
 * no call blocks for long, so a cooperative caller (Fogu's scheduler) polls
 * the queues (sub.poll, broker.events) instead of waiting in native code.
 *
 * Requests:   {"op": "<name>", "args": [ ... ]}
 *   broker.start      [opts] → {"$h", "$t": "broker", tcp, tls, ws, wss}
 *   broker.stats      [b]          broker.clients [b]     broker.kick [b, clientId]
 *   broker.retained   [b, filter]  broker.hooks [b, [event names]]
 *   broker.events     [b, max] → [event…]  (auth/intercept events carry an "id")
 *   broker.reply      [b, id, answer]      (answers an auth/intercept event)
 *   inline.publish    [b, topic, payload, opts]   → deliveries
 *   inline.publishMany [b, [[topic, payload]…], opts]
 *   inline.subscribe  [b, filter | [filters], opts] → {"$h", "$t": "sub", id, filters}
 *   sub.poll          [sub, max] → [[topic, payload, qos, retain, from, props]…]
 *   sub.info          [sub] → {queued, dropped, closed}
 *   matches [filter, topic] · validFilter [filter] · version [] · count []
 *
 * Responses:  {"ok": <value>}        success ("s": 1 when it holds {"$b"} buffers)
 *             {"err": "<message>"}   operational error (Fogu: an `error` value)
 *             {"fatal": "<message>"} programming error (Fogu: stops the program)
 *
 * Values: handles {"$h": id}, buffers {"$b": "<hex>"}, durations {"$d": ns}
 * (an int is milliseconds). Payloads come back as a JSON string when they
 * are UTF-8, else as a buffer.
 */
#ifndef FOGU_MQTTD_H
#define FOGU_MQTTD_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Runs one request. The result belongs to the library and stays valid until
   the next fmq_call on the same thread (do not free it). */
const char *fmq_call(const char *request_json);

/* Releases a handle: closes a broker (listeners, connections; the ports are
   free when it returns) or ends an inline subscription. */
void fmq_release(uint64_t handle);

/* Live handles (for leak checks). */
uint64_t fmq_count(void);

#ifdef __cplusplus
}
#endif

#endif
