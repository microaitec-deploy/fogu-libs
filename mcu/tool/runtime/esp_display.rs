
// ==== display and touch (runtime/esp_display.rs, ESP chips) ====================
// `mcu.display()`: a SPI TFT (ILI9341 or ST7789) through mipidsi and
// embedded-graphics, on SPI3 (ESP32) / SPI2 (ESP32-C3) at 40 MHz, pins from
// the board profile or the options (crate::DISPLAY_* in main.rs).
// `mcu.touch()`: an XPT2046 resistive touch controller, bit-banged (it is
// slow anyway, 2 MHz at most), with a linear calibration. Both are only
// compiled into programs that use them.

use embedded_graphics::mono_font::{ascii, MonoTextStyleBuilder};
use embedded_graphics::pixelcolor::raw::RawU16;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Baseline, Text};
use embedded_hal_bus::spi::ExclusiveDevice;
use mipidsi::interface::SpiInterface;
use mipidsi::options::{ColorInversion, ColorOrder, Orientation, Rotation};

type DispSpi = esp_hal::spi::master::Spi<'static, esp_hal::Blocking>;
type DispDev = ExclusiveDevice<DispSpi, Output<'static>, esp_hal::delay::Delay>;
type DispIf = SpiInterface<'static, DispDev, Output<'static>>;
type Disp = mipidsi::Display<DispIf, crate::DisplayModel, mipidsi::NoResetPin>;

static mut DISP: Option<Disp> = None;
static mut DISP_BUF: [u8; 512] = [0; 512];
/// Width and height after the rotation; the rotation (0..3).
static mut DISP_W: i32 = 0;
static mut DISP_H: i32 = 0;
static mut DISP_ROT: u8 = 1;

fn disp() -> &'static mut Disp {
    match unsafe { (*(&raw mut DISP)).as_mut() } {
        Some(d) => d,
        None => fail(E_UNSET, 0),
    }
}

/// `mcu.rgb(r, g, b)`: an RGB565 color (each part 0..255).
pub fn rgb(r: i32, g: i32, b: i32) -> i32 {
    let c = |v: i32| v.clamp(0, 255) as u16;
    (((c(r) >> 3) << 11) | ((c(g) >> 2) << 5) | (c(b) >> 3)) as i32
}

fn color(c: i32) -> Rgb565 {
    Rgb565::from(RawU16::new(c as u16))
}

#[derive(Clone, Copy)]
pub struct Display {
    on: bool,
}

impl Display {
    pub const NONE: Display = Display { on: false };

    /// Starts the display (rotation 0..3: 0 portrait, 1 landscape, …) and clears it to black.
    pub fn new(rotation: i32, line: u16) -> Display {
        unsafe {
            if (*(&raw const DISP)).is_some() {
                return Display { on: true };
            }
        }
        let (sck, mosi, miso, cs, dc, bl) = crate::DISPLAY_PINS;
        let cfg = esp_hal::spi::master::Config::default()
            .with_frequency(Rate::from_mhz(crate::DISPLAY_MHZ))
            .with_mode(esp_hal::spi::Mode::_0);
        #[cfg(target_arch = "xtensa")]
        let unit = unsafe { esp_hal::peripherals::SPI3::steal() };
        #[cfg(not(target_arch = "xtensa"))]
        let unit = unsafe { esp_hal::peripherals::SPI2::steal() };
        let Ok(spi) = esp_hal::spi::master::Spi::new(unit, cfg) else { fail(E_UNSET, line) };
        let mut spi = spi.with_sck(unsafe { AnyPin::steal(sck) }).with_mosi(unsafe { AnyPin::steal(mosi) });
        if miso != 255 {
            spi = spi.with_miso(unsafe { AnyPin::steal(miso) });
        }
        let cs = Output::new(unsafe { AnyPin::steal(cs) }, Level::High, OutputConfig::default());
        let dc = Output::new(unsafe { AnyPin::steal(dc) }, Level::Low, OutputConfig::default());
        let Ok(dev) = ExclusiveDevice::new(spi, cs, esp_hal::delay::Delay::new()) else { fail(E_UNSET, line) };
        let di = SpiInterface::new(dev, dc, unsafe { &mut *(&raw mut DISP_BUF) });
        let rot = match rotation & 3 {
            0 => Rotation::Deg0,
            1 => Rotation::Deg90,
            2 => Rotation::Deg180,
            _ => Rotation::Deg270,
        };
        let mut orient = Orientation::new().rotate(rot);
        if crate::DISPLAY_MIRROR {
            orient = orient.flip_horizontal();
        }
        let (w, h) = crate::DISPLAY_SIZE;
        let builder = mipidsi::Builder::new(crate::DISPLAY_MODEL, di)
            .display_size(w, h)
            .orientation(orient)
            .invert_colors(if crate::DISPLAY_INVERT { ColorInversion::Inverted } else { ColorInversion::Normal })
            .color_order(if crate::DISPLAY_BGR { ColorOrder::Bgr } else { ColorOrder::Rgb });
        let Ok(mut d) = builder.init(&mut esp_hal::delay::Delay::new()) else { fail(E_UNSET, line) };
        let _ = d.clear(Rgb565::BLACK);
        if bl != 255 {
            let mut b = Output::new(unsafe { AnyPin::steal(bl) }, Level::High, OutputConfig::default());
            b.set_high();
            core::mem::forget(b); // keep the backlight on
        }
        unsafe {
            let (rw, rh) = if rotation & 1 == 1 { (h as i32, w as i32) } else { (w as i32, h as i32) };
            DISP_W = rw;
            DISP_H = rh;
            DISP_ROT = (rotation & 3) as u8;
            *(&raw mut DISP) = Some(d);
        }
        Display { on: true }
    }

    fn d(self) -> &'static mut Disp {
        if !self.on {
            fail(E_UNSET, 0);
        }
        disp()
    }

    pub fn width(self) -> i32 {
        unsafe { DISP_W }
    }
    pub fn height(self) -> i32 {
        unsafe { DISP_H }
    }
    pub fn fill(self, c: i32) {
        let _ = self.d().clear(color(c));
    }
    pub fn pixel(self, x: i32, y: i32, c: i32) {
        let _ = Pixel(Point::new(x, y), color(c)).draw(self.d());
    }
    fn rect_styled(self, x: i32, y: i32, w: i32, h: i32, style: PrimitiveStyle<Rgb565>) {
        if w <= 0 || h <= 0 {
            return;
        }
        let _ = Rectangle::new(Point::new(x, y), Size::new(w as u32, h as u32)).into_styled(style).draw(self.d());
    }
    pub fn rect(self, x: i32, y: i32, w: i32, h: i32, c: i32) {
        self.rect_styled(x, y, w, h, PrimitiveStyle::with_stroke(color(c), 1));
    }
    pub fn fill_rect(self, x: i32, y: i32, w: i32, h: i32, c: i32) {
        self.rect_styled(x, y, w, h, PrimitiveStyle::with_fill(color(c)));
    }
    pub fn line(self, x0: i32, y0: i32, x1: i32, y1: i32, c: i32) {
        let _ = Line::new(Point::new(x0, y0), Point::new(x1, y1)).into_styled(PrimitiveStyle::with_stroke(color(c), 1)).draw(self.d());
    }
    fn circle_styled(self, x: i32, y: i32, r: i32, style: PrimitiveStyle<Rgb565>) {
        if r <= 0 {
            return;
        }
        let _ = Circle::with_center(Point::new(x, y), (2 * r + 1) as u32).into_styled(style).draw(self.d());
    }
    pub fn circle(self, x: i32, y: i32, r: i32, c: i32) {
        self.circle_styled(x, y, r, PrimitiveStyle::with_stroke(color(c), 1));
    }
    pub fn fill_circle(self, x: i32, y: i32, r: i32, c: i32) {
        self.circle_styled(x, y, r, PrimitiveStyle::with_fill(color(c)));
    }

    /// Text with the top-left corner at (x, y); size 1 (6×10), 2 (9×15), 3 (10×20)
    /// or 4 (bold 10×20); `bg` < 0: transparent. Returns the x after the text.
    pub fn text(self, x: i32, y: i32, s: Str, c: i32, size: i32, bg: i32) -> i32 {
        let font = match size {
            i32::MIN..=1 => &ascii::FONT_6X10,
            2 => &ascii::FONT_9X15,
            3 => &ascii::FONT_10X20,
            _ => &ascii::FONT_10X20,
        };
        let mut b = MonoTextStyleBuilder::new().font(font).text_color(color(c));
        if bg >= 0 {
            b = b.background_color(color(bg));
        }
        let text = core::str::from_utf8(s.as_bytes()).unwrap_or("?");
        match Text::with_baseline(text, Point::new(x, y), b.build(), Baseline::Top).draw(self.d()) {
            Ok(p) => p.x,
            Err(_) => x,
        }
    }

    pub fn backlight(self, on: bool) {
        let bl = crate::DISPLAY_PINS.5;
        if bl != 255 {
            Pin::at(0, bl).write(on);
        }
    }
}

// ---- XPT2046 touch ---------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct Touch {
    on: bool,
}

static mut TOUCH_CAL: (i32, i32, i32, i32) = (300, 3800, 250, 3750);
static mut TOUCH_RAW: (i32, i32, i32) = (0, 0, 0);
static mut TOUCH_XY: (i32, i32) = (0, 0);
static mut TOUCH_DOWN: bool = false;
/// Handler slots of onTouch / onRelease (0xFF: none) and when the controller was last read.
static mut TOUCH_SLOTS: (u8, u8) = (0xFF, 0xFF);
static mut TOUCH_LAST: u32 = 0;

fn xpt_pins() -> (Pin, Pin, Pin, Pin, Pin) {
    let (clk, mosi, miso, cs, irq) = crate::TOUCH_PINS;
    (Pin::at(0, clk), Pin::at(0, mosi), Pin::at(0, miso), Pin::at(0, cs), Pin::at(0, irq))
}

/// One 12-bit conversion: command byte out, 16 bits in (MSB first, mode 0, about 1 MHz).
fn xpt_read(cmd: u8) -> i32 {
    let (clk, mosi, miso, _, _) = xpt_pins();
    let tick = || {
        let t = micros_u32();
        while micros_u32().wrapping_sub(t) < 1 {}
    };
    for i in (0..8).rev() {
        mosi.write(cmd & (1 << i) != 0);
        tick();
        clk.high();
        tick();
        clk.low();
    }
    mosi.low();
    let mut v: u32 = 0;
    for _ in 0..16 {
        tick();
        clk.high();
        tick();
        v = (v << 1) | miso.read() as u32;
        clk.low();
    }
    ((v >> 3) & 0xFFF) as i32
}

/// Reads the controller: pressure, then X and Y (median of 3 of each).
fn touch_sample() {
    let (_, _, _, cs, _) = xpt_pins();
    cs.low();
    let z1 = xpt_read(0xB1);
    let z2 = xpt_read(0xC1);
    let z = z1 + 4095 - z2;
    let med = |cmd: u8| {
        let (mut a, mut b, mut c) = (xpt_read(cmd), xpt_read(cmd), xpt_read(cmd));
        if a > b {
            core::mem::swap(&mut a, &mut b);
        }
        if b > c {
            core::mem::swap(&mut b, &mut c);
        }
        if a > b {
            core::mem::swap(&mut a, &mut b);
        }
        b
    };
    let x = med(0xD1);
    let y = med(0x91);
    let _ = xpt_read(0x90); // power down, pen interrupt on
    cs.high();
    let down = z > 400 && z < 4095;
    unsafe {
        TOUCH_RAW = (x, y, if down { z } else { 0 });
        if down {
            // landscape (rotation 1) coordinates from the calibration, then the display's rotation
            let (x0, x1, y0, y1) = TOUCH_CAL;
            let lx = ((x - x0) * 320 / (x1 - x0).max(1)).clamp(0, 319);
            let ly = ((y - y0) * 240 / (y1 - y0).max(1)).clamp(0, 239);
            TOUCH_XY = match DISP_ROT {
                0 => (239 - ly, lx),
                2 => (ly, 319 - lx),
                3 => (319 - lx, 239 - ly),
                _ => (lx, ly),
            };
        }
        TOUCH_DOWN = down;
    }
}

impl Touch {
    pub const NONE: Touch = Touch { on: false };

    /// The calibration: raw readings at the left and right edge, and at the top
    /// and bottom edge, of the display held in landscape (rotation 1).
    pub fn new(x0: i32, x1: i32, y0: i32, y1: i32) -> Touch {
        let (clk, mosi, miso, cs, irq) = xpt_pins();
        cs.output();
        cs.high();
        clk.output();
        mosi.output();
        miso.input(0);
        irq.input(0);
        unsafe { TOUCH_CAL = (x0, x1, y0, y1) };
        touch_sample();
        Touch { on: true }
    }
    fn check(self) {
        if !self.on {
            fail(E_UNSET, 0);
        }
    }
    /// Reads the controller now: true while the screen is pressed.
    pub fn touched(self) -> bool {
        self.check();
        touch_sample();
        unsafe { TOUCH_DOWN }
    }
    /// Position of the last touch, in display pixels (for the display's rotation).
    pub fn x(self) -> i32 {
        unsafe { TOUCH_XY.0 }
    }
    pub fn y(self) -> i32 {
        unsafe { TOUCH_XY.1 }
    }
    pub fn raw_x(self) -> i32 {
        unsafe { TOUCH_RAW.0 }
    }
    pub fn raw_y(self) -> i32 {
        unsafe { TOUCH_RAW.1 }
    }
    pub fn pressure(self) -> i32 {
        unsafe { TOUCH_RAW.2 }
    }
    pub fn on_touch(self, slot: u8) {
        self.check();
        unsafe { TOUCH_SLOTS.0 = slot };
    }
    pub fn on_release(self, slot: u8) {
        self.check();
        unsafe { TOUCH_SLOTS.1 = slot };
    }
}

/// At every delay / poll: reads the touch controller every 20 ms while a
/// handler or a widget waits for it, raises onTouch / onRelease on a change,
/// and runs the widgets.
pub fn touch_poll() {
    unsafe {
        let (t, r) = TOUCH_SLOTS;
        let ui = crate::UI && NWID > 0;
        if t == 0xFF && r == 0xFF && !ui {
            return;
        }
        let now = millis() as u32;
        if now.wrapping_sub(TOUCH_LAST) < 20 {
            return;
        }
        TOUCH_LAST = now;
        let was = TOUCH_DOWN;
        touch_sample();
        if TOUCH_DOWN && !was && t != 0xFF {
            event(t);
        }
        if !TOUCH_DOWN && was && r != 0xFF {
            event(r);
        }
        if ui {
            ui_step(TOUCH_DOWN, TOUCH_XY.0, TOUCH_XY.1);
        }
    }
}

