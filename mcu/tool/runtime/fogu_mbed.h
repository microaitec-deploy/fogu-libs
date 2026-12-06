// fogu_mbed.h — the runtime of Fogu programs compiled for Mbed OS 6
// (`fogu mcu mbed app.fg`). Header-only; main.cpp is generated next to it.
//
// The rules are the ones of the other boards: ints are 32-bit and checked
// (overflow, division by zero and a value outside its sized type stop the
// program with the Fogu line), a str holds up to FG_TEXT bytes, and event
// handlers never run inside an interrupt — an interrupt only sets a bit, and
// fg::poll() (called by mcu.delay, at the top of every loop and by mcu.poll())
// calls the Fogu function in the main thread.
#ifndef FOGU_MBED_H
#define FOGU_MBED_H

#include "mbed.h"
#include <cstdint>
#include <cstdio>
#include <cstring>

#ifndef FG_TEXT
#define FG_TEXT 64
#endif
#ifndef FG_HANDLERS
#define FG_HANDLERS 1
#endif
#ifndef FG_GESTURES
#define FG_GESTURES 1
#endif

// generated in main.cpp
extern const char FG_SOURCE[];
void fg_dispatch(uint32_t bits);

namespace fg {

// ---- runtime errors ---------------------------------------------------------

enum : uint8_t { E_OVERFLOW = 1, E_DIV_ZERO, E_NEG_POW, E_NO_RETURN, E_STR_FULL, E_NOT_INT, E_RANGE, E_SHIFT, E_CHAR, E_BYTE, E_INDEX };

inline const char *message(uint8_t code) {
    switch (code) {
        case E_OVERFLOW: return "integer overflow";
        case E_DIV_ZERO: return "division by zero";
        case E_NEG_POW: return "negative integer exponent in '**'";
        case E_NO_RETURN: return "function ended without returning a value";
        case E_STR_FULL: return "text too long for a str (see FG_TEXT)";
        case E_NOT_INT: return "the text is not an integer";
        case E_RANGE: return "value out of range for its sized type";
        case E_SHIFT: return "negative shift count";
        case E_CHAR: return "a char is exactly one character";
        case E_BYTE: return "a byte must be 0..255";
        default: return "index out of range";
    }
}

[[noreturn]] inline void fail(uint8_t code, uint16_t line) {
    printf("\r\n[fogu] runtime error");
    if (line > 0) {
        printf(" at %s:%u", FG_SOURCE, (unsigned)line);
    }
    printf(": %s (program stopped)\r\n", message(code));
    fflush(stdout);
    while (true) {
        ThisThread::sleep_for(1s);
    }
}

// ---- checked integers -------------------------------------------------------

inline int32_t add(int32_t a, int32_t b, uint16_t line) {
    int32_t r;
    if (__builtin_add_overflow(a, b, &r)) fail(E_OVERFLOW, line);
    return r;
}
inline int32_t sub(int32_t a, int32_t b, uint16_t line) {
    int32_t r;
    if (__builtin_sub_overflow(a, b, &r)) fail(E_OVERFLOW, line);
    return r;
}
inline int32_t mul(int32_t a, int32_t b, uint16_t line) {
    int32_t r;
    if (__builtin_mul_overflow(a, b, &r)) fail(E_OVERFLOW, line);
    return r;
}
inline int32_t div(int32_t a, int32_t b, uint16_t line) {
    if (b == 0) fail(E_DIV_ZERO, line);
    if (a == INT32_MIN && b == -1) fail(E_OVERFLOW, line);
    return a / b;
}
inline int32_t rem(int32_t a, int32_t b, uint16_t line) {
    if (b == 0) fail(E_DIV_ZERO, line);
    if (a == INT32_MIN && b == -1) fail(E_OVERFLOW, line);
    return a % b;
}
inline int32_t neg(int32_t a, uint16_t line) {
    if (a == INT32_MIN) fail(E_OVERFLOW, line);
    return -a;
}
inline int32_t pow(int32_t a, int32_t b, uint16_t line) {
    if (b < 0) fail(E_NEG_POW, line);
    int32_t r = 1;
    for (int32_t i = 0; i < b; i++) r = mul(r, a, line);
    return r;
}
/// a << n: bits shifted out are lost; 32 or more shifts everything out.
inline int32_t shl(int32_t a, int32_t n, uint16_t line) {
    if (n < 0) fail(E_SHIFT, line);
    return n > 31 ? 0 : (int32_t)((uint32_t)a << n);
}
/// a >> n, keeping the sign.
inline int32_t shr(int32_t a, int32_t n, uint16_t line) {
    if (n < 0) fail(E_SHIFT, line);
    int32_t k = n > 31 ? 31 : n;
    // an arithmetic shift, written without relying on >> of a negative number
    return a >= 0 ? (int32_t)((uint32_t)a >> k) : (int32_t) ~(~(uint32_t)a >> k);
}
/// A value bound to a sized type: it must be inside the type's range.
inline int32_t range(int32_t v, int32_t lo, int32_t hi, uint16_t line) {
    if (v < lo || v > hi) fail(E_RANGE, line);
    return v;
}

// ---- str --------------------------------------------------------------------

struct Str {
    uint8_t n;
    char d[FG_TEXT];

    Str() : n(0) {}
    Str(const char *s, uint16_t line) : n(0) {
        for (; *s; s++) push(*s, line);
    }
    void push(char c, uint16_t line) {
        if (n >= FG_TEXT) fail(E_STR_FULL, line);
        d[n++] = c;
    }
    int32_t len() const { return n; }
    /// char(n): the one character with this code.
    static Str of_code(int32_t c, uint16_t line) {
        if (c < 0 || c > 255) fail(E_BYTE, line);
        Str r;
        r.push((char)c, line);
        return r;
    }
    /// s.code(): the code of the first character.
    int32_t code(uint16_t line) const {
        if (n == 0) fail(E_INDEX, line);
        return (uint8_t)d[0];
    }
    static Str concat(const Str &a, const Str &b, uint16_t line) {
        Str r = a;
        for (uint8_t i = 0; i < b.n; i++) r.push(b.d[i], line);
        return r;
    }
    /// The text of an int, as print shows it.
    static Str of_int(int32_t v, uint16_t line) {
        char buf[12];
        snprintf(buf, sizeof buf, "%ld", (long)v);
        return Str(buf, line);
    }
    bool eq(const Str &o) const { return n == o.n && memcmp(d, o.d, n) == 0; }
    int32_t to_int(uint16_t line) const {
        if (n == 0) fail(E_NOT_INT, line);
        uint8_t i = 0;
        bool minus = d[0] == '-';
        if (minus) i = 1;
        if (i >= n) fail(E_NOT_INT, line);
        int32_t v = 0;
        for (; i < n; i++) {
            if (d[i] < '0' || d[i] > '9') fail(E_NOT_INT, line);
            v = sub(mul(v, 10, line), d[i] - '0', line);
        }
        return minus ? v : neg(v, line);
    }
};

/// A str bound to `char`: it must be exactly one character.
inline Str one_char(const Str &s, uint16_t line) {
    if (s.n != 1) fail(E_CHAR, line);
    return s;
}

// ---- print ------------------------------------------------------------------

inline void print_int(int32_t v) { printf("%ld", (long)v); }
inline void print_bool(bool v) { printf(v ? "true" : "false"); }
inline void print_lit(const char *s) { printf("%s", s); }
inline void print_str(const Str &s) { printf("%.*s", (int)s.n, s.d); }
/// A duration (whole milliseconds), as Fogu shows it: 1500ms, 2s, 5m, 1h.
inline void print_dur(int32_t ms) {
    if (ms == 0) {
        printf("0s");
    } else if (ms % 3600000 == 0) {
        printf("%ldh", (long)(ms / 3600000));
    } else if (ms % 60000 == 0) {
        printf("%ldm", (long)(ms / 60000));
    } else if (ms % 1000 == 0) {
        printf("%lds", (long)(ms / 1000));
    } else {
        printf("%ldms", (long)ms);
    }
}
inline void sep() { printf(" "); }
inline void newline() {
    printf("\r\n");
    fflush(stdout);
}

// ---- time -------------------------------------------------------------------

/// Milliseconds since start; safe inside an interrupt.
inline int32_t millis() { return (int32_t)(us_ticker_read() / 1000u); }

// ---- pins -------------------------------------------------------------------

// The pull of each pin the program configured. Mbed's pin classes set the
// pull when they are constructed, so a second object on a pin (a watcher on a
// button that already has its pull-up) must be given the pin's pull again,
// or it would silently remove it.
struct PinPull {
    PinName name;
    PinMode mode;
};
static PinPull pulls[16];
static uint8_t npulls = 0;

inline PinMode pull_of(PinName name) {
    for (uint8_t i = 0; i < npulls; i++) {
        if (pulls[i].name == name) return pulls[i].mode;
    }
    return PullNone;
}
inline void set_pull(PinName name, PinMode mode) {
    for (uint8_t i = 0; i < npulls; i++) {
        if (pulls[i].name == name) {
            pulls[i].mode = mode;
            return;
        }
    }
    if (npulls < 16) pulls[npulls++] = {name, mode};
}

struct Pin {
    PinName name;
    DigitalInOut *io;

    Pin() : name(NC), io(nullptr) {}
    explicit Pin(PinName n) : name(n), io(nullptr) {}
    DigitalInOut &port() {
        if (!io) io = new DigitalInOut(name);
        return *io;
    }
    Pin output() {
        port().output();
        return *this;
    }
    /// pull: 0 none, 1 up, 2 down.
    Pin input(int pull) {
        PinMode mode = pull == 1 ? PullUp : pull == 2 ? PullDown : PullNone;
        set_pull(name, mode);
        port().input();
        port().mode(mode);
        return *this;
    }
    void write(bool v) { port().write(v ? 1 : 0); }
    bool read() { return port().read() != 0; }
    void toggle() { port().write(port().read() ? 0 : 1); }
};

// ---- events: interrupts set bits, poll() calls the Fogu handlers ------------

static volatile uint32_t pending = 0;
static bool dispatching = false;
/// mcu.every: period (0 = not a timer) and next due time, in ms.
static int32_t period[FG_HANDLERS];
static int32_t next_due[FG_HANDLERS];

/// An event for handler `slot`; callable from an interrupt.
inline void event(uint8_t slot) {
    core_util_critical_section_enter();
    pending |= 1u << slot;
    core_util_critical_section_exit();
}

inline void every(int32_t ms, uint8_t slot) {
    if (slot < FG_HANDLERS) {
        period[slot] = ms < 1 ? 1 : ms;
        next_due[slot] = millis() + period[slot];
    }
}

// A watched pin: its level changed (1), a click (2), a double click (3),
// pressed (4), released (5) —
// recognized inside the pin's interrupt, or by sampling the pin in poll().
struct Gesture {
    InterruptIn *irq;
    DigitalIn *in;
    uint8_t slot, kind;
    bool level, raw, one, used;
    uint16_t since, quiet, window;
    int32_t first;
};
static Gesture gestures[FG_GESTURES];
static uint8_t ngestures = 0;

/// The pin of gesture g is now at `level` (accepted as stable): is that the gesture?
inline bool gesture_step(Gesture &g, bool level, int32_t now) {
    if (level == g.level) return false;
    g.level = level;
    if (g.kind == 1) return true;
    // a button to GND with a pull-up: pressed is low, released is high
    if (g.kind == 4) return !level;            // onPress
    if (g.kind == 2 || g.kind == 5) return level; // onClick (released after a press), onRelease
    if (!level) return false;
    if (g.one && now - g.first <= (int32_t)g.window) {
        g.one = false;
        return true;
    }
    g.one = true;
    g.first = now;
    return false;
}

/// An edge of a pin watched with its interrupt (runs inside the interrupt).
inline void gesture_edge(uint8_t index) {
    Gesture &g = gestures[index];
    int32_t now = millis();
    // contact bounce: edges right after an accepted one are ignored
    // (gestures_poll settles the level if the last one was)
    if ((uint16_t)((uint16_t)now - g.since) < g.quiet) return;
    bool level = g.irq->read() != 0;
    g.since = (uint16_t)now;
    g.raw = level;
    if (gesture_step(g, level, now)) event(g.slot);
}

template <int N> struct EdgeThunk {
    static void call() { gesture_edge(N); }
};
inline Callback<void()> edge_callback(uint8_t index) {
    switch (index) {
        case 0: return &EdgeThunk<0>::call;
        case 1: return &EdgeThunk<1>::call;
        case 2: return &EdgeThunk<2>::call;
        case 3: return &EdgeThunk<3>::call;
        case 4: return &EdgeThunk<4>::call;
        case 5: return &EdgeThunk<5>::call;
        case 6: return &EdgeThunk<6>::call;
        default: return &EdgeThunk<7>::call;
    }
}

/// pin.onChange (kind 1), pin.onClick (2), pin.onDblClick (3) for handler `slot`.
/// pull: 0 as the pin is, 1 pull-up (buttons).
inline void on_gesture(Pin pin, uint8_t kind, uint8_t slot, bool interrupt, int pull, int32_t quiet_ms, int32_t window_ms) {
    if (ngestures >= FG_GESTURES || ngestures >= 8) return;
    uint8_t index = ngestures++;
    Gesture &g = gestures[index];
    g.slot = slot;
    g.kind = kind;
    g.one = false;
    g.used = true;
    g.quiet = (uint16_t)quiet_ms;
    g.window = (uint16_t)window_ms;
    g.since = (uint16_t)millis();
    g.irq = nullptr;
    g.in = nullptr;
    // a button gets its pull-up; any other watcher keeps the pin as it is
    if (pull == 1) set_pull(pin.name, PullUp);
    PinMode mode = pull_of(pin.name);
    if (interrupt) {
        g.irq = new InterruptIn(pin.name, mode);
        g.level = g.raw = g.irq->read() != 0;
        g.irq->rise(edge_callback(index));
        g.irq->fall(edge_callback(index));
    } else {
        g.in = new DigitalIn(pin.name, mode);
        g.level = g.raw = g.in->read() != 0;
    }
}

/// Samples the watched pins: the gestures of the pins without an interrupt,
/// and the others after a bounce. Returns the handlers to run.
inline uint32_t gestures_poll() {
    uint32_t bits = 0;
    int32_t now = millis();
    for (uint8_t i = 0; i < ngestures; i++) {
        Gesture &g = gestures[i];
        bool raw = (g.irq ? g.irq->read() : g.in->read()) != 0;
        core_util_critical_section_enter();
        bool fired = false;
        bool settle = true;
        if (raw != g.raw) {
            g.raw = raw;
            g.since = (uint16_t)now;
            settle = g.quiet == 0;
        }
        if (settle && raw != g.level && (uint16_t)((uint16_t)now - g.since) >= g.quiet) {
            fired = gesture_step(g, raw, now);
        }
        core_util_critical_section_exit();
        if (fired) bits |= 1u << g.slot;
    }
    return bits;
}

/// Runs the handlers of the events that happened since the last call. Never
/// re-entered: a handler that waits does not run handlers inside itself.
inline void poll() {
    if (dispatching) return;
    core_util_critical_section_enter();
    uint32_t bits = pending;
    pending = 0;
    core_util_critical_section_exit();
    bits |= gestures_poll();
    int32_t now = millis();
    for (int i = 0; i < FG_HANDLERS; i++) {
        if (period[i] > 0 && now - next_due[i] >= 0) {
            next_due[i] += period[i];
            if (now - next_due[i] >= 0) next_due[i] = now + period[i]; // fell behind: no burst
            bits |= 1u << i;
        }
    }
    if (bits) {
        dispatching = true;
        fg_dispatch(bits);
        dispatching = false;
    }
}

/// Waits `ms` milliseconds; event handlers run meanwhile.
inline void delay_ms(int32_t ms) {
    int32_t end = millis() + (ms < 0 ? 0 : ms);
    poll();
    while (millis() - end < 0) {
        ThisThread::sleep_for(1ms);
        poll();
    }
}

/// The top-level code has finished: the chip idles (handlers keep running).
[[noreturn]] inline void idle() {
    fflush(stdout);
    while (true) {
        delay_ms(1000);
    }
}

inline void init() {
    for (int i = 0; i < FG_HANDLERS; i++) {
        period[i] = 0;
        next_due[i] = 0;
    }
}

} // namespace fg

#endif
