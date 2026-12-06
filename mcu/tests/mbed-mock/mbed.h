// A stand-in for Mbed OS on a PC, to test the programs `fogu mcu mbed`
// generates without a board or an ARM compiler: the handful of Mbed classes
// the generated code and fogu_mbed.h use, over a simulated clock and
// simulated pins.
//
//   g++ -std=c++17 -I tests/mbed-mock -I <project> <project>/main.cpp -o app
//   FOGU_MOCK_SECONDS=3 FOGU_MOCK_EVENTS="500:BUTTON1:0,560:BUTTON1:1" ./app
//
// FOGU_MOCK_EVENTS: "ms:pin:level,…" — at that time the pin goes to that level
// (pin: BUTTON1, LED1 or a number). FOGU_MOCK_SECONDS: the program is stopped
// after that much simulated time (default 2).
#ifndef MBED_H
#define MBED_H

#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

using namespace std::chrono_literals;

// ---- pins -------------------------------------------------------------------

#define FG_PORT(P, B) \
    P##_0 = B, P##_1, P##_2, P##_3, P##_4, P##_5, P##_6, P##_7, P##_8, P##_9, P##_10, P##_11, P##_12, P##_13, P##_14, P##_15

enum PinName {
    FG_PORT(PA, 0x00),
    FG_PORT(PB, 0x10),
    FG_PORT(PC, 0x20),
    FG_PORT(PD, 0x30),
    FG_PORT(PE, 0x40),
    FG_PORT(PH, 0x70),
    LED1 = PA_5,
    BUTTON1 = PC_13,
    NC = 0xFF
};
enum PinMode { PullNone, PullUp, PullDown };

template <typename F> class Callback;
template <> class Callback<void()> {
  public:
    Callback() : f(nullptr) {}
    Callback(void (*fn)()) : f(fn) {}
    void operator()() const {
        if (f) f();
    }
    explicit operator bool() const { return f != nullptr; }

  private:
    void (*f)();
};

namespace mock {

struct Event {
    uint64_t at_us;
    int pin;
    bool level;
};

struct Irq {
    int pin;
    Callback<void()> rise, fall;
};

inline uint64_t &now_us() {
    static uint64_t t = 0;
    return t;
}
inline bool *levels() {
    static bool l[256];
    static bool init = false;
    if (!init) {
        init = true;
        for (auto &x : l) x = false;
    }
    return l;
}
inline bool *driven() {
    static bool d[256] = {false};
    return d;
}
inline std::vector<Irq *> &irqs() {
    static std::vector<Irq *> v;
    return v;
}
inline int &led_toggles() {
    static int n = 0;
    return n;
}
inline int pin_of(const char *s) {
    if (!strcmp(s, "BUTTON1")) return BUTTON1;
    if (!strcmp(s, "LED1")) return LED1;
    return atoi(s);
}
inline std::vector<Event> &events() {
    static std::vector<Event> v;
    static bool loaded = false;
    if (!loaded) {
        loaded = true;
        const char *e = getenv("FOGU_MOCK_EVENTS");
        if (e) {
            char *copy = strdup(e);
            for (char *tok = strtok(copy, ","); tok; tok = strtok(nullptr, ",")) {
                char pin[32];
                unsigned long ms;
                int level;
                if (sscanf(tok, "%lu:%31[^:]:%d", &ms, pin, &level) == 3) {
                    v.push_back({(uint64_t)ms * 1000u, pin_of(pin), level != 0});
                }
            }
            free(copy);
        }
    }
    return v;
}
inline uint64_t end_us() {
    static uint64_t end = 0;
    if (!end) {
        const char *s = getenv("FOGU_MOCK_SECONDS");
        end = (uint64_t)((s ? atof(s) : 2.0) * 1e6);
    }
    return end;
}
/// A pull makes an undriven pin read that level.
inline void pull(int pin, PinMode mode) {
    if (pin >= 0 && pin < 256 && !driven()[pin]) {
        levels()[pin] = mode == PullUp;
    }
}
/// Time passes: scheduled pin changes happen and their interrupts fire.
inline void advance(uint64_t us) {
    uint64_t target = now_us() + us;
    static size_t next = 0;
    auto &ev = events();
    while (next < ev.size() && ev[next].at_us <= target) {
        const Event e = ev[next++];
        if (e.at_us > now_us()) now_us() = e.at_us;
        bool was = levels()[e.pin];
        levels()[e.pin] = e.level;
        driven()[e.pin] = true;
        if (was != e.level) {
            for (Irq *i : irqs()) {
                if (i->pin == e.pin) {
                    if (e.level) i->rise(); else i->fall();
                }
            }
        }
    }
    now_us() = target;
    if (now_us() >= end_us()) {
        fflush(stdout);
        printf("[mock] %.2f s simulated, LED toggled %d time(s)\n", now_us() / 1e6, led_toggles());
        exit(0);
    }
}

} // namespace mock

class DigitalInOut {
  public:
    explicit DigitalInOut(PinName p) : pin(p), out(false) {}
    void output() { out = true; }
    void input() { out = false; }
    void mode(PinMode m) { mock::pull(pin, m); }
    void write(int v) {
        bool level = v != 0;
        if (pin == LED1 && mock::levels()[pin] != level) mock::led_toggles()++;
        mock::levels()[pin] = level;
        mock::driven()[pin] = true;
    }
    int read() { return mock::levels()[pin] ? 1 : 0; }

  private:
    int pin;
    bool out;
};

class DigitalIn {
  public:
    explicit DigitalIn(PinName p, PinMode m = PullNone) : pin(p) { mock::pull(pin, m); }
    int read() { return mock::levels()[pin] ? 1 : 0; }

  private:
    int pin;
};

class InterruptIn {
  public:
    explicit InterruptIn(PinName p, PinMode m = PullNone) {
        irq.pin = p;
        mock::pull(p, m);
        mock::irqs().push_back(&irq);
    }
    void rise(Callback<void()> f) { irq.rise = f; }
    void fall(Callback<void()> f) { irq.fall = f; }
    int read() { return mock::levels()[irq.pin] ? 1 : 0; }

  private:
    mock::Irq irq;
};

namespace ThisThread {
template <class Rep, class Period> inline void sleep_for(std::chrono::duration<Rep, Period> d) {
    mock::advance((uint64_t)std::chrono::duration_cast<std::chrono::microseconds>(d).count());
}
} // namespace ThisThread

/// The microsecond ticker. Every read lets a little time pass, so a loop that
/// only watches the clock still makes progress.
inline uint32_t us_ticker_read() {
    mock::advance(1);
    return (uint32_t)mock::now_us();
}
inline void core_util_critical_section_enter() {}
inline void core_util_critical_section_exit() {}

#endif
