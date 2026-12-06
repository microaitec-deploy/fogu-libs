/* fogu_gpio.h — the C ABI of the native core of the Fogu `gpio` library.
 *
 * Every operation is one JSON request: {"op": "<name>", "args": [...]}.
 * The response is {"ok": value}, {"err": message} (an operational error)
 * or {"fatal": message} (a programming error). Native objects (pins,
 * watches, PWM outputs, buses) travel as {"$h": id, ...}; binary data as
 * {"$b": "<hex>"}; durations as {"$d": nanoseconds}.
 *
 * No call blocks: edge events are queued by native threads and polled with
 * the "watch.poll" operation.
 */
#ifndef FOGU_GPIO_H
#define FOGU_GPIO_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Runs one request. The returned string belongs to the library and stays
 * valid until the next fgpio_call on the same thread (do not free it). */
const char *fgpio_call(const char *request_json);

/* Releases one native object (a pin goes back to the kernel, a watch stops,
 * a PWM output is disabled, a bus is closed). Unknown handles are ignored. */
void fgpio_release(uint64_t handle);

/* How many native objects are alive. */
uint64_t fgpio_count(void);

#ifdef __cplusplus
}
#endif

#endif
