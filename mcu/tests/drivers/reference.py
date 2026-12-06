#!/usr/bin/env python3
"""Where the expected values of the driver tests come from.

Each function below is a datasheet formula written out directly (not a port
of the driver): the floating-point one where the datasheet gives one, so that
the driver's integer arithmetic is checked against an independent
computation. Running this file prints every value the scenarios in this
folder expect (`run.sh` compares what the firmware prints with those lines),
and regenerates nothing: the numbers in the `.expected` files were copied
from this output by hand and are kept there so that a change here cannot
silently move them.

    python3 tests/drivers/reference.py
"""


def s16(v):
    return v - 65536 if v > 32767 else v


def s8(v):
    return v - 256 if v > 127 else v


def i32(v):
    """C's int32 wrap check: the reference integer code must never leave 32 bits."""
    assert -2**31 <= v < 2**31, v
    return v


# ---- BME280 / BMP280 --------------------------------------------------------------
# BST-BMP280-DS001 §8.2 "Compensation formula in 32 bit fixed point" (C code of
# the datasheet, with Python's >> being C's arithmetic shift) and §8.1 (double).

def bmp280_int(c, adc_t, adc_p):
    T1, T2, T3, P1, P2, P3, P4, P5, P6, P7, P8, P9 = c
    var1 = i32(i32(((adc_t >> 3) - (T1 << 1)) * T2) >> 11)
    var2 = i32(i32(i32(((adc_t >> 4) - T1) * ((adc_t >> 4) - T1)) >> 12) * T3) >> 14
    t_fine = var1 + var2
    t = (t_fine * 5 + 128) >> 8
    var1 = (t_fine >> 1) - 64000
    var2 = i32((i32((var1 >> 2) * (var1 >> 2)) >> 11) * P6)
    var2 = i32(var2 + i32(i32(var1 * P5) << 1))
    var2 = i32((var2 >> 2) + (P4 << 16))
    var1 = (i32(i32(P3 * (i32((var1 >> 2) * (var1 >> 2)) >> 13)) >> 3) + (i32(P2 * var1) >> 1)) >> 18
    var1 = i32((32768 + var1) * P1) >> 15
    if var1 == 0:
        return t, 0, t_fine
    p = ((1048576 - adc_p) - (var2 >> 12)) * 3125
    assert 0 <= p < 2**32
    if p < 0x80000000:
        p = (p << 1) // var1
    else:
        p = (p // var1) * 2
    var1 = i32(P9 * (i32((p >> 3) * (p >> 3)) >> 13)) >> 12
    var2 = i32((p >> 2) * P8) >> 13
    p = p + ((var1 + var2 + P7) >> 4)
    return t, p, t_fine


def bmp280_float(c, adc_t, adc_p):
    T1, T2, T3, P1, P2, P3, P4, P5, P6, P7, P8, P9 = c
    var1 = (adc_t / 16384.0 - T1 / 1024.0) * T2
    var2 = ((adc_t / 131072.0 - T1 / 8192.0) ** 2) * T3
    t_fine = var1 + var2
    t = t_fine / 5120.0
    var1 = t_fine / 2.0 - 64000.0
    var2 = var1 * var1 * P6 / 32768.0
    var2 = var2 + var1 * P5 * 2.0
    var2 = var2 / 4.0 + P4 * 65536.0
    var1 = (P3 * var1 * var1 / 524288.0 + P2 * var1) / 524288.0
    var1 = (1.0 + var1 / 32768.0) * P1
    p = 1048576.0 - adc_p
    p = (p - var2 / 4096.0) * 6250.0 / var1
    var1 = P9 * p * p / 2147483648.0
    var2 = p * P8 / 32768.0
    p = p + (var1 + var2 + P7) / 16.0
    return t, p, t_fine


# BST-BME280-DS002 §4.2.3 (int32) and §8.1 (double) humidity.
def bme280_h_int(h, t_fine, adc_h):
    H1, H2, H3, H4, H5, H6 = h
    v = t_fine - 76800
    v = i32(i32((i32(i32((adc_h << 14) - (H4 << 20) - i32(H5 * v)) + 16384)) >> 15) *
            (i32(i32((i32(i32(i32(v * H6) >> 10) * (i32(i32(v * H3) >> 11) + 32768)) >> 10) + 2097152) * H2 + 8192) >> 14))
    v = v - (i32(i32((v >> 15) * (v >> 15)) >> 7) * H1 >> 4)
    v = max(v, 0)
    v = min(v, 419430400)
    return v >> 12  # %RH * 1024


def bme280_h_float(h, t_fine, adc_h):
    H1, H2, H3, H4, H5, H6 = h
    x = t_fine - 76800.0
    x = (adc_h - (H4 * 64.0 + H5 / 16384.0 * x)) * (H2 / 65536.0 * (1.0 + H6 / 67108864.0 * x * (1.0 + H3 / 67108864.0 * x)))
    x = x * (1.0 - H1 * x / 524288.0)
    return min(max(x, 0.0), 100.0)


def altitude_m(p, p0):
    """The international barometric formula, as the BMP180 datasheet gives it."""
    return 44330.0 * (1.0 - (p / p0) ** (1 / 5.255))


def bytes_le16(values):
    out = []
    for v in values:
        v &= 0xFFFF
        out += [v & 0xFF, v >> 8]
    return out


def bme280():
    print("== bme280")
    # the calibration and raw values of the BMP280 datasheet's worked example (§3.12)
    c = (27504, 26435, -1000, 36477, -10685, 3024, 2855, 140, -7, 15500, -14600, 6000)
    adc_t, adc_p = 519888, 415148
    t, p, t_fine = bmp280_int(c, adc_t, adc_p)
    tf, pf, _ = bmp280_float(c, adc_t, adc_p)
    print("datasheet example: int T=%d (0.01 C) P=%d Pa t_fine=%d; double T=%.2f P=%.2f" % (t, p, t_fine, tf, pf))
    # a BME280: the same T and P coefficients plus humidity ones of the usual size
    h = (75, 370, 0, 313, 50, 30)
    adc_h = 30000
    hq = bme280_h_int(h, t_fine, adc_h)
    hf = bme280_h_float(h, t_fine, adc_h)
    print("humidity: int %d/1024 = %.3f %%  -> %d (0.01 %%); double %.3f %%" % (hq, hq / 1024.0, hq * 100 >> 10, hf))
    print("calibration bytes 0x88..: " + " ".join("%d" % b for b in bytes_le16(c)))
    e4, e5, e6 = (h[3] >> 4) & 0xFF, (h[3] & 0x0F) | ((h[4] & 0x0F) << 4), (h[4] >> 4) & 0xFF
    print("calibration 0xA1: %d; 0xE1..: %s" % (h[0], " ".join("%d" % b for b in bytes_le16([h[1]]) + [h[2], e4, e5, e6, h[5] & 0xFF])))
    print("data 0xF7..: %d %d %d %d %d %d %d %d" % (adc_p >> 12, (adc_p >> 4) & 0xFF, (adc_p & 0xF) << 4, adc_t >> 12, (adc_t >> 4) & 0xFF, (adc_t & 0xF) << 4, adc_h >> 8, adc_h & 0xFF))
    # a second point: cold and low pressure (the second branch of the pressure division)
    adc_t2, adc_p2, adc_h2 = 430000, 300000, 22000
    t, p, t_fine = bmp280_int(c, adc_t2, adc_p2)
    tf, pf, _ = bmp280_float(c, adc_t2, adc_p2)
    hq = bme280_h_int(h, t_fine, adc_h2)
    print("second point (%d, %d, %d): int T=%d P=%d H=%d (0.01 %%); double T=%.2f P=%.2f H=%.3f" % (adc_t2, adc_p2, adc_h2, t, p, hq * 100 >> 10, tf, pf, bme280_h_float(h, t_fine, adc_h2)))
    for p_, p0 in ((100656, 101325), (89875, 101325), (30000, 101325), (101325, 100000)):
        print("altitude at %d Pa (sea level %d): %.1f m" % (p_, p0, altitude_m(p_, p0)))


def altitude_table():
    """The table of drivers/bme280.fg: altitude in decimetres + 10000 at p/p0 = 16/64 .. 68/64, 3 bytes each."""
    out = []
    for k in range(16, 69):
        v = round(altitude_m(k / 64.0, 1.0) * 10) + 10000
        assert 0 <= v < 2**24
        out += [v >> 16, (v >> 8) & 0xFF, v & 0xFF]
    return out


if __name__ == "__main__":
    import sys
    if len(sys.argv) > 1 and sys.argv[1] == "altitude-table":
        t = altitude_table()
        for i in range(0, len(t), 12):
            print("    " + " ".join("0x%02X," % b for b in t[i:i + 12]))
        sys.exit(0)
    bme280()
