
// ==== widgets (runtime/esp_ui.rs, with the display) ==============================
// mcu.ui: button, toggle, checkbox, radio, slider, stepper, progress, label,
// input (with an on-screen keyboard), select (dropdown), list, tabs, panel
// (row / column layout) and dialog. A fixed table of NW entries; a widget value
// is its index. Touch is debounced (two samples in a row, 40 ms) and hit-tested
// with the calibrated coordinates in touch_poll (every 20 ms at delay / poll);
// events go through the ordinary handler machinery (event bits + ui_take_*).
// Only linked into programs that create widgets (crate::UI).

const NW: usize = 40;
const W_BUTTON: u8 = 1;
const W_TOGGLE: u8 = 2;
const W_CHECK: u8 = 3;
const W_RADIO: u8 = 4;
const W_SLIDER: u8 = 5;
const W_STEPPER: u8 = 6;
const W_PROGRESS: u8 = 7;
const W_LABEL: u8 = 8;
const W_INPUT: u8 = 9;
const W_SELECT: u8 = 10;
const W_LIST: u8 = 11;
const W_TABS: u8 = 12;
const W_PANEL: u8 = 13;
const W_DIALOG: u8 = 14;

/// Screen number of widgets shown on every screen (tabs).
const ALL_SCREENS: u8 = 255;

/// What `mcu.ui.*({ … })` sets; the compiler fills in the options given.
#[derive(Clone, Copy)]
pub struct WOpts {
    pub kind: u8,
    pub screen: i32,
    pub parent: u8,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub text: Str,
    pub items: &'static [u8],
    pub value: i32,
    pub min: i32,
    pub max: i32,
    pub step: i32,
    pub group: i32,
    pub rows: i32,
    pub color: i32,
    pub fg: i32,
    pub size: i32,
    pub numeric: bool,
    pub column: bool,
    pub gap: i32,
    pub pad: i32,
    pub ok: &'static [u8],
    pub cancel: &'static [u8],
}

impl WOpts {
    pub const DEF: WOpts = WOpts {
        kind: 0,
        screen: -1,
        parent: 0xFF,
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        text: Str::EMPTY,
        items: b"",
        value: 0,
        min: 0,
        max: 100,
        step: 1,
        group: 0,
        rows: 0,
        color: -1,
        fg: -1,
        size: 0,
        numeric: false,
        column: false,
        gap: 6,
        pad: 6,
        ok: b"",
        cancel: b"",
    };
}

#[derive(Clone, Copy)]
struct Wd {
    o: WOpts,
    visible: bool,
    enabled: bool,
    pressed: bool,
    /// list / select: first visible row; panel: layout cursor and line height.
    scroll: i32,
    cur_x: i32,
    cur_y: i32,
    line: i32,
    click_slot: u8,
    change_slot: u8,
    submit_slot: u8,
    click_pending: bool,
    change_pending: bool,
    submit_pending: bool,
}

impl Wd {
    const NONE: Wd = Wd {
        o: WOpts::DEF,
        visible: true,
        enabled: true,
        pressed: false,
        scroll: 0,
        cur_x: 0,
        cur_y: 0,
        line: 0,
        click_slot: 0xFF,
        change_slot: 0xFF,
        submit_slot: 0xFF,
        click_pending: false,
        change_pending: false,
        submit_pending: false,
    };
}

static mut WIDGETS: [Wd; NW] = [Wd::NONE; NW];
static mut NWID: usize = 0;
static mut UI_SCREEN: u8 = 0;
/// Theme: background, text, accent (buttons, sliders), "on" color (switches), font size.
static mut TH_BG: i32 = 0x0000;
static mut TH_FG: i32 = 0xFFFF;
static mut TH_ACCENT: i32 = 0x1AD9; // rgb(30, 90, 200)
static mut TH_ON: i32 = 0x2DAA; // rgb(40, 180, 80)
static mut TH_SIZE: u8 = 2;
/// The widget under the finger (0xFF: none) and the debounce counters.
static mut UI_ACTIVE: u8 = 0xFF;
static mut UI_DOWN_N: u8 = 0;
static mut UI_UP_N: u8 = 0;
static mut UI_HELD: bool = false;
/// A modal on top of the screen: 0 none, 1 keyboard (for UI_MODAL_W), 2 select list, 3 dialog.
static mut UI_MODAL: u8 = 0;
static mut UI_MODAL_W: u8 = 0xFF;
static mut KB_TEXT: Str = Str::EMPTY;
static mut KB_SYMBOLS: bool = false;
static mut KB_SHIFT: bool = false;

const GREY: i32 = 0x8410;
const DARK: i32 = 0x31A6;
const ROW_H: i32 = 30;

fn wd(i: u8) -> &'static mut Wd {
    match unsafe { (*(&raw mut WIDGETS)).get_mut(i as usize) } {
        Some(w) if w.o.kind != 0 => w,
        _ => fail(E_UNSET, 0),
    }
}

fn font_w(size: u8) -> i32 {
    match size {
        0 | 1 => 6,
        2 => 9,
        _ => 10,
    }
}
fn font_h(size: u8) -> i32 {
    match size {
        0 | 1 => 10,
        2 => 15,
        _ => 20,
    }
}

fn dsp() -> Display {
    Display { on: true }
}

/// The `n`-th item of a "a|b|c" list (flash on no chip here: plain bytes).
fn item(items: &[u8], n: i32) -> Str {
    let mut k = 0;
    for part in items.split(|&c| c == b'|') {
        if k == n {
            return Str::of_lossy(part);
        }
        k += 1;
    }
    Str::EMPTY
}
fn item_count(items: &[u8]) -> i32 {
    if items.is_empty() { 0 } else { items.iter().filter(|&&c| c == b'|').count() as i32 + 1 }
}

fn int_str(v: i32) -> Str {
    let s = str_begin(0);
    print_int(v);
    str_end(s)
}

/// A widget handle (`mcu.ui.*`).
#[derive(Clone, Copy)]
pub struct Widget(pub u8);

/// `mcu.ui.theme({ bg, fg, accent, on, size })`: -1 keeps a value.
pub fn ui_theme(bg: i32, fg: i32, accent: i32, on: i32, size: i32) {
    unsafe {
        if bg >= 0 {
            TH_BG = bg;
        }
        if fg >= 0 {
            TH_FG = fg;
        }
        if accent >= 0 {
            TH_ACCENT = accent;
        }
        if on >= 0 {
            TH_ON = on;
        }
        if size > 0 {
            TH_SIZE = size.clamp(1, 3) as u8;
        }
    }
}

/// Creates a widget; sizes left at 0 take the kind's default, a widget `in` a
/// panel is placed by the panel.
pub fn ui_new(mut o: WOpts) -> Widget {
    let _ = disp();
    unsafe {
        if NWID >= NW {
            fail(E_NO_UNIT, 0);
        }
        let i = NWID;
        NWID += 1;
        if o.size <= 0 {
            o.size = TH_SIZE as i32;
        }
        o.size = o.size.clamp(1, 3);
        let size = o.size as u8;
        let fw = font_w(size);
        let fh = font_h(size);
        let tw = o.text.len() * fw;
        let n_items = item_count(o.items);
        let (dw, dh) = match o.kind {
            W_BUTTON => (tw + 24, fh + 18),
            W_TOGGLE => (52 + if tw > 0 { tw + 8 } else { 0 }, 28),
            W_CHECK | W_RADIO => (26 + if tw > 0 { tw + 8 } else { 0 }, 26),
            W_SLIDER => (200, 30),
            W_STEPPER => (130, fh + 18),
            W_PROGRESS => (200, 16),
            W_LABEL => (tw.max(fw), fh + 4),
            W_INPUT | W_SELECT => (180, fh + 14),
            W_LIST => (200, ROW_H * if o.rows > 0 { o.rows } else { 4 }),
            W_TABS => (DISP_W, 30),
            W_PANEL => (DISP_W, 60),
            _ => (260, 130),
        };
        if o.w <= 0 {
            o.w = dw;
        }
        if o.h <= 0 {
            o.h = dh;
        }
        if o.kind == W_TABS {
            o.screen = ALL_SCREENS as i32;
            o.max = (n_items - 1).max(0);
        }
        if matches!(o.kind, W_SELECT | W_LIST) {
            o.min = 0;
            o.max = (n_items - 1).max(0);
        }
        if o.kind == W_DIALOG {
            o.x = (DISP_W - o.w) / 2;
            o.y = (DISP_H - o.h) / 2;
        }
        // placed by its panel: the panel's screen and the next free spot
        if o.parent != 0xFF {
            let p = &mut WIDGETS[o.parent as usize];
            if o.screen < 0 {
                o.screen = p.o.screen;
            }
            let (px, py, pw) = (p.o.x + p.o.pad, p.o.y + p.o.pad, p.o.w - 2 * p.o.pad);
            if p.o.column {
                o.x = px;
                o.y = py + p.cur_y;
                p.cur_y += o.h + p.o.gap;
            } else {
                if p.cur_x > 0 && p.cur_x + o.w > pw {
                    p.cur_x = 0;
                    p.cur_y += p.line + p.o.gap;
                    p.line = 0;
                }
                o.x = px + p.cur_x;
                o.y = py + p.cur_y;
                p.cur_x += o.w + p.o.gap;
                p.line = p.line.max(o.h);
            }
        }
        if o.screen < 0 {
            o.screen = UI_SCREEN as i32;
        }
        if o.color < 0 {
            o.color = match o.kind {
                W_TOGGLE | W_CHECK | W_RADIO | W_PROGRESS => TH_ON,
                W_LABEL | W_PANEL => TH_BG,
                _ => TH_ACCENT,
            };
        }
        if o.fg < 0 {
            o.fg = TH_FG;
        }
        o.value = match o.kind {
            W_TOGGLE | W_CHECK | W_RADIO => (o.value != 0) as i32,
            _ => o.value.clamp(o.min, o.max.max(o.min)),
        };
        WIDGETS[i] = Wd { o, visible: o.kind != W_DIALOG, ..Wd::NONE };
        if o.kind == W_RADIO && o.value != 0 {
            radio_clear(i as u8);
        }
        draw(i as u8);
        Widget(i as u8)
    }
}

fn on_screen(w: &Wd) -> bool {
    if w.o.kind == W_DIALOG {
        return w.visible; // a modal: on whatever screen it is opened
    }
    let s = unsafe { UI_SCREEN };
    w.visible && (w.o.screen as u8 == s || w.o.screen as u8 == ALL_SCREENS)
}

/// Draws widget `i` if it is on the current screen (and no modal covers it).
fn draw(i: u8) {
    let w = *wd(i);
    if !on_screen(&w) || (unsafe { UI_MODAL } != 0 && w.o.kind != W_DIALOG) {
        return;
    }
    let d = dsp();
    let o = &w.o;
    let (x, y, ww, hh) = (o.x, o.y, o.w, o.h);
    let bg = unsafe { TH_BG };
    let fg = if w.enabled { o.fg } else { GREY };
    let size = o.size as u8;
    let center = |s: &Str, cx: i32, cy: i32, c: i32, b: i32| {
        let tw = s.len() * font_w(size);
        d.text(cx - tw / 2, cy - font_h(size) / 2, *s, c, size as i32, b);
    };
    let label = |tx: i32| {
        if o.text.len() > 0 {
            d.text(tx, y + hh / 2 - font_h(size) / 2, o.text, fg, size as i32, bg);
        }
    };
    match o.kind {
        W_BUTTON => {
            let fill = if !w.enabled { DARK } else if w.pressed { fg } else { o.color };
            let tc = if w.pressed && w.enabled { o.color } else { fg };
            d.fill_rect(x, y, ww, hh, fill);
            d.rect(x, y, ww, hh, if w.enabled { fg } else { GREY });
            center(&o.text, x + ww / 2, y + hh / 2, tc, fill);
        }
        W_TOGGLE => {
            d.fill_rect(x, y, ww, hh, bg);
            let on = o.value != 0;
            let track = if !w.enabled { DARK } else if on { o.color } else { GREY };
            d.fill_rect(x, y + 2, 52, hh - 4, track);
            let kx = if on { x + 52 - hh / 2 - 2 } else { x + hh / 2 + 2 };
            d.fill_circle(kx, y + hh / 2, hh / 2 - 4, fg);
            label(x + 60);
        }
        W_CHECK => {
            d.fill_rect(x, y, ww, hh, bg);
            d.rect(x, y, hh, hh, fg);
            d.fill_rect(x + 2, y + 2, hh - 4, hh - 4, if o.value != 0 && w.enabled { o.color } else if o.value != 0 { GREY } else { bg });
            if o.value != 0 {
                d.line(x + 5, y + hh / 2, x + hh / 2 - 1, y + hh - 6, fg);
                d.line(x + hh / 2 - 1, y + hh - 6, x + hh - 5, y + 5, fg);
            }
            label(x + hh + 8);
        }
        W_RADIO => {
            d.fill_rect(x, y, ww, hh, bg);
            d.circle(x + hh / 2, y + hh / 2, hh / 2 - 1, fg);
            d.fill_circle(x + hh / 2, y + hh / 2, hh / 2 - 5, if o.value != 0 { if w.enabled { o.color } else { GREY } } else { bg });
            label(x + hh + 8);
        }
        W_SLIDER => {
            d.fill_rect(x, y, ww, hh, bg);
            let r = hh / 2 - 2;
            let span = (o.max - o.min).max(1);
            let kx = x + r + (ww - 2 * r) * (o.value - o.min) / span;
            d.fill_rect(x + r, y + hh / 2 - 3, kx - x - r, 6, if w.enabled { o.color } else { DARK });
            d.fill_rect(kx, y + hh / 2 - 3, x + ww - r - kx, 6, GREY);
            d.fill_circle(kx, y + hh / 2, r, fg);
        }
        W_STEPPER => {
            let bw = hh;
            let fill = if w.enabled { o.color } else { DARK };
            d.fill_rect(x, y, bw, hh, fill);
            d.fill_rect(x + ww - bw, y, bw, hh, fill);
            d.fill_rect(x + bw, y, ww - 2 * bw, hh, bg);
            d.rect(x, y, ww, hh, fg);
            center(&Str::of_lossy(b"-"), x + bw / 2, y + hh / 2, fg, fill);
            center(&Str::of_lossy(b"+"), x + ww - bw / 2, y + hh / 2, fg, fill);
            center(&int_str(o.value), x + ww / 2, y + hh / 2, fg, bg);
        }
        W_PROGRESS => {
            let span = (o.max - o.min).max(1);
            let fw = (ww - 2) * (o.value - o.min) / span;
            d.fill_rect(x + 1, y + 1, fw, hh - 2, o.color);
            d.fill_rect(x + 1 + fw, y + 1, ww - 2 - fw, hh - 2, bg);
            d.rect(x, y, ww, hh, fg);
        }
        W_LABEL => {
            d.fill_rect(x, y, ww, hh, o.color);
            d.text(x, y + 2, o.text, fg, size as i32, o.color);
        }
        W_INPUT | W_SELECT => {
            d.fill_rect(x, y, ww, hh, bg);
            d.rect(x, y, ww, hh, if w.enabled { o.fg } else { GREY });
            let t = if o.kind == W_SELECT { item(o.items, o.value) } else { o.text };
            let maxc = ((ww - 12 - if o.kind == W_SELECT { 16 } else { 0 }) / font_w(size)).max(1);
            let shown = if t.len() > maxc { t.slice(t.len() - maxc, t.len()) } else { t };
            d.text(x + 6, y + hh / 2 - font_h(size) / 2, shown, fg, size as i32, bg);
            if o.kind == W_SELECT {
                // a small "v"
                let (cx, cy) = (x + ww - 12, y + hh / 2);
                d.line(cx - 5, cy - 3, cx, cy + 3, fg);
                d.line(cx, cy + 3, cx + 5, cy - 3, fg);
            }
        }
        W_LIST => draw_list(&w, x, y, ww, hh),
        W_TABS => {
            let n = item_count(o.items).max(1);
            let tw = ww / n;
            for k in 0..n {
                let sel = k == o.value;
                let fill = if sel { o.color } else { DARK };
                d.fill_rect(x + k * tw, y, tw - 1, hh, fill);
                center(&item(o.items, k), x + k * tw + tw / 2, y + hh / 2, fg, fill);
            }
        }
        W_PANEL => {
            if o.color != bg {
                d.fill_rect(x, y, ww, hh, o.color);
            }
            d.rect(x, y, ww, hh, DARK);
            if o.text.len() > 0 {
                d.text(x + 6, y - font_h(1) / 2, o.text, fg, 1, bg);
            }
        }
        _ => {
            // dialog
            d.fill_rect(x, y, ww, hh, DARK);
            d.rect(x, y, ww, hh, fg);
            d.text(x + 10, y + 10, o.text, fg, size as i32, DARK);
            let (okr, car) = dialog_buttons(&w);
            let ok = if o.ok.is_empty() { Str::of_lossy(b"OK") } else { Str::of_lossy(o.ok) };
            d.fill_rect(okr.0, okr.1, okr.2, okr.3, o.color);
            center(&ok, okr.0 + okr.2 / 2, okr.1 + okr.3 / 2, fg, o.color);
            if !o.cancel.is_empty() {
                d.fill_rect(car.0, car.1, car.2, car.3, GREY);
                center(&Str::of_lossy(o.cancel), car.0 + car.2 / 2, car.1 + car.3 / 2, fg, GREY);
            }
        }
    }
}

fn dialog_buttons(w: &Wd) -> ((i32, i32, i32, i32), (i32, i32, i32, i32)) {
    let o = &w.o;
    let bh = 34;
    let by = o.y + o.h - bh - 10;
    if o.cancel.is_empty() {
        ((o.x + o.w / 2 - 50, by, 100, bh), (0, 0, 0, 0))
    } else {
        ((o.x + o.w - 110, by, 100, bh), (o.x + 10, by, 100, bh))
    }
}

/// A list's rows and, when they do not all fit, up / down arrows on the right.
fn draw_list(w: &Wd, x: i32, y: i32, ww: i32, hh: i32) {
    let d = dsp();
    let o = &w.o;
    let bg = unsafe { TH_BG };
    let n = item_count(o.items);
    let rows = (hh / ROW_H).max(1);
    let arrows = n > rows;
    let lw = if arrows { ww - 30 } else { ww };
    for r in 0..rows {
        let k = w.scroll + r;
        let ry = y + r * ROW_H;
        let sel = k == o.value && k < n;
        let fill = if sel { o.color } else { bg };
        d.fill_rect(x, ry, lw, ROW_H, fill);
        if k < n {
            d.text(x + 6, ry + ROW_H / 2 - font_h(o.size as u8) / 2, item(o.items, k), o.fg, o.size, fill);
        }
        d.line(x, ry + ROW_H - 1, x + lw - 1, ry + ROW_H - 1, DARK);
    }
    d.rect(x, y, ww, hh, GREY);
    if arrows {
        let ax = x + ww - 30;
        d.fill_rect(ax, y, 30, hh / 2, DARK);
        d.fill_rect(ax, y + hh / 2, 30, hh - hh / 2, DARK);
        d.line(ax + 8, y + hh / 4 + 4, ax + 15, y + hh / 4 - 4, o.fg);
        d.line(ax + 15, y + hh / 4 - 4, ax + 22, y + hh / 4 + 4, o.fg);
        d.line(ax + 8, y + 3 * hh / 4 - 4, ax + 15, y + 3 * hh / 4 + 4, o.fg);
        d.line(ax + 15, y + 3 * hh / 4 + 4, ax + 22, y + 3 * hh / 4 - 4, o.fg);
    }
}

fn erase(i: u8) {
    let w = *wd(i);
    if w.o.screen as u8 == unsafe { UI_SCREEN } || w.o.screen as u8 == ALL_SCREENS {
        dsp().fill_rect(w.o.x, w.o.y, w.o.w, w.o.h, unsafe { TH_BG });
    }
}

/// `mcu.ui.show(screen)`: clears the display and draws that screen's widgets
/// (and the ones on every screen, the tabs).
pub fn ui_show(screen: i32) {
    unsafe {
        UI_SCREEN = screen.clamp(0, 254) as u8;
        UI_ACTIVE = 0xFF;
        UI_HELD = false;
        UI_MODAL = 0;
        for i in 0..NWID {
            if WIDGETS[i].o.kind == W_TABS {
                WIDGETS[i].o.value = (UI_SCREEN as i32).min(WIDGETS[i].o.max);
            }
        }
        redraw();
    }
}

fn redraw() {
    unsafe {
        dsp().fill(TH_BG);
        // panels first, so their children are drawn on top
        for i in 0..NWID {
            if WIDGETS[i].o.kind == W_PANEL {
                draw(i as u8);
            }
        }
        for i in 0..NWID {
            if WIDGETS[i].o.kind != W_PANEL && WIDGETS[i].o.kind != W_DIALOG {
                draw(i as u8);
            }
        }
    }
}

pub fn ui_screen() -> i32 {
    unsafe { UI_SCREEN as i32 }
}

fn interactive(k: u8) -> bool {
    !matches!(k, W_LABEL | W_PROGRESS | W_PANEL | W_DIALOG)
}

fn hit(w: &Wd, x: i32, y: i32) -> bool {
    let m = 6; // a finger is not a stylus
    on_screen(w) && w.enabled && interactive(w.o.kind) && x >= w.o.x - m && x < w.o.x + w.o.w + m && y >= w.o.y - m && y < w.o.y + w.o.h + m
}

fn inside(r: (i32, i32, i32, i32), x: i32, y: i32) -> bool {
    x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3
}

fn slider_set(i: u8, x: i32) {
    let w = wd(i);
    let r = w.o.h / 2 - 2;
    let span = (w.o.w - 2 * r).max(1);
    let mut v = w.o.min + ((x - w.o.x - r).clamp(0, span) * (w.o.max - w.o.min) + span / 2) / span;
    v = w.o.min + (v - w.o.min) / w.o.step.max(1) * w.o.step.max(1);
    if v != w.o.value {
        w.o.value = v;
        changed(i);
        draw(i);
    }
}

fn changed(i: u8) {
    let w = wd(i);
    if w.change_slot != 0xFF {
        w.change_pending = true;
        event(w.change_slot);
    }
}

fn clicked(i: u8) {
    let w = wd(i);
    if w.click_slot != 0xFF {
        w.click_pending = true;
        event(w.click_slot);
    }
}

/// Unchecks the other radios of the same group (and screen).
fn radio_clear(i: u8) {
    let (g, s) = (wd(i).o.group, wd(i).o.screen);
    unsafe {
        for k in 0..NWID {
            let w = &mut WIDGETS[k];
            if k != i as usize && w.o.kind == W_RADIO && w.o.group == g && w.o.screen == s && w.o.value != 0 {
                w.o.value = 0;
                draw(k as u8);
            }
        }
    }
}

/// One debounced touch sample for the widgets (from touch_poll).
fn ui_step(down: bool, x: i32, y: i32) {
    unsafe {
        if down {
            UI_UP_N = 0;
            UI_DOWN_N = UI_DOWN_N.saturating_add(1);
            if UI_DOWN_N < 2 {
                return;
            }
            if UI_MODAL != 0 {
                UI_HELD = true;
                return; // modals act on the release
            }
            if !UI_HELD {
                UI_HELD = true;
                UI_ACTIVE = 0xFF;
                for i in (0..NWID).rev() {
                    if hit(&WIDGETS[i], x, y) {
                        UI_ACTIVE = i as u8;
                        break;
                    }
                }
            }
            let a = UI_ACTIVE;
            if a == 0xFF {
                return;
            }
            match WIDGETS[a as usize].o.kind {
                W_SLIDER => slider_set(a, x),
                W_BUTTON => {
                    let ins = hit(&WIDGETS[a as usize], x, y);
                    if ins != WIDGETS[a as usize].pressed {
                        WIDGETS[a as usize].pressed = ins;
                        draw(a);
                    }
                }
                _ => {}
            }
            return;
        }
        UI_DOWN_N = 0;
        UI_UP_N = UI_UP_N.saturating_add(1);
        if UI_UP_N < 2 || !UI_HELD {
            return;
        }
        UI_HELD = false;
        let (lx, ly) = TOUCH_XY; // where the finger was last
        if UI_MODAL != 0 {
            modal_tap(lx, ly);
            return;
        }
        let a = UI_ACTIVE;
        UI_ACTIVE = 0xFF;
        if a == 0xFF {
            return;
        }
        let ins = hit(&WIDGETS[a as usize], lx, ly);
        let w = &mut WIDGETS[a as usize];
        match w.o.kind {
            W_BUTTON => {
                w.pressed = false;
                draw(a);
                if ins {
                    clicked(a);
                }
            }
            W_TOGGLE | W_CHECK if ins => {
                w.o.value = (w.o.value == 0) as i32;
                draw(a);
                changed(a);
                clicked(a);
            }
            W_RADIO if ins => {
                if w.o.value == 0 {
                    w.o.value = 1;
                    draw(a);
                    radio_clear(a);
                    changed(a);
                }
                clicked(a);
            }
            W_STEPPER if ins => {
                let v = if lx < w.o.x + w.o.w / 2 { w.o.value - w.o.step } else { w.o.value + w.o.step };
                let v = v.clamp(w.o.min, w.o.max);
                if v != w.o.value {
                    w.o.value = v;
                    draw(a);
                    changed(a);
                }
            }
            W_SLIDER => clicked(a),
            W_TABS if ins => {
                let n = item_count(w.o.items).max(1);
                let k = ((lx - w.o.x) * n / w.o.w.max(1)).clamp(0, n - 1);
                clicked(a);
                if k != w.o.value {
                    ui_show(k);
                    changed(a);
                }
            }
            W_LIST if ins => list_tap(a, lx, ly),
            W_INPUT if ins => open_keyboard(a),
            W_SELECT if ins => open_select(a),
            _ => {}
        }
    }
}

fn list_tap(a: u8, x: i32, y: i32) {
    let w = wd(a);
    let n = item_count(w.o.items);
    let rows = (w.o.h / ROW_H).max(1);
    if n > rows && x >= w.o.x + w.o.w - 30 {
        // the arrows: a page up / down
        let up = y < w.o.y + w.o.h / 2;
        let s = if up { w.scroll - rows + 1 } else { w.scroll + rows - 1 };
        w.scroll = s.clamp(0, (n - rows).max(0));
        draw(a);
        return;
    }
    let k = w.scroll + (y - w.o.y) / ROW_H;
    if k >= 0 && k < n {
        if k != w.o.value {
            w.o.value = k;
            draw(a);
            changed(a);
        }
        clicked(a);
    }
}

// ---- modals: select list, keyboard, dialog -----------------------------------------

fn open_select(a: u8) {
    unsafe {
        UI_MODAL = 2;
        UI_MODAL_W = a;
        let w = wd(a);
        let rows = (DISP_H - 40) / ROW_H;
        w.scroll = (w.o.value - rows / 2).clamp(0, (item_count(w.o.items) - rows).max(0));
    }
    draw_select();
}

fn draw_select() {
    let a = unsafe { UI_MODAL_W };
    let w = *wd(a);
    let d = dsp();
    let bg = unsafe { TH_BG };
    d.fill(bg);
    let rows = (unsafe { DISP_H } - 40) / ROW_H;
    let mut lw = w;
    lw.o.size = w.o.size;
    draw_list(&lw, 0, 0, unsafe { DISP_W }, rows * ROW_H);
    let by = unsafe { DISP_H } - 36;
    d.fill_rect(0, by, unsafe { DISP_W }, 36, DARK);
    let t = Str::of_lossy(b"Cancel");
    d.text(unsafe { DISP_W } / 2 - t.len() * 9 / 2, by + 10, t, w.o.fg, 2, DARK);
}

pub fn open_keyboard(a: u8) {
    unsafe {
        UI_MODAL = 1;
        UI_MODAL_W = a;
        KB_TEXT = wd(a).o.text;
        KB_SYMBOLS = false;
        KB_SHIFT = false;
    }
    draw_keyboard();
}

const KB_ROWS: [&[u8]; 3] = [b"qwertyuiop", b"asdfghjkl", b"zxcvbnm"];
const KB_SYM: [&[u8]; 3] = [b"1234567890", b"-/:;()$&@", b".,?!'\"#%"];
const KB_NUM: [&[u8]; 4] = [b"123", b"456", b"789", b"-0."];

fn kb_numeric() -> bool {
    wd(unsafe { UI_MODAL_W }).o.numeric
}

/// The keys: (x, y, w, h, code); codes: a character, 1 backspace, 2 OK, 3 cancel, 4 symbols, 5 shift, 6 space.
fn kb_keys(mut f: impl FnMut(i32, i32, i32, i32, u8)) {
    let (sw, sh) = unsafe { (DISP_W, DISP_H) };
    let top = 40;
    let bottom_h = 40;
    if kb_numeric() {
        let kw = sw / 4;
        let kh = (sh - top - 4) / 4;
        for (r, row) in KB_NUM.iter().enumerate() {
            for (c, &ch) in row.iter().enumerate() {
                f(c as i32 * kw, top + r as i32 * kh, kw - 2, kh - 2, ch);
            }
        }
        f(3 * kw, top, kw - 2, kh - 2, 1);
        f(3 * kw, top + kh, kw - 2, kh - 2, 3);
        f(3 * kw, top + 2 * kh, kw - 2, 2 * kh - 2, 2);
        return;
    }
    let rows = unsafe { if KB_SYMBOLS { KB_SYM } else { KB_ROWS } };
    let kh = (sh - top - bottom_h) / 3;
    for (r, row) in rows.iter().enumerate() {
        let kw = sw / 10;
        let off = (sw - row.len() as i32 * kw) / 2;
        for (c, &ch) in row.iter().enumerate() {
            f(off + c as i32 * kw, top + r as i32 * kh, kw - 2, kh - 2, ch);
        }
    }
    let by = sh - bottom_h;
    let u = sw / 8;
    f(0, by, u - 2, bottom_h - 2, 5);
    f(u, by, u - 2, bottom_h - 2, 4);
    f(2 * u, by, 3 * u - 2, bottom_h - 2, 6);
    f(5 * u, by, u - 2, bottom_h - 2, 1);
    f(6 * u, by, u - 2, bottom_h - 2, 3);
    f(7 * u, by, u - 2, bottom_h - 2, 2);
}

fn kb_label(code: u8) -> Str {
    let shift = unsafe { KB_SHIFT };
    match code {
        1 => Str::of_lossy(b"<-"),
        2 => Str::of_lossy(b"OK"),
        3 => Str::of_lossy(b"X"),
        4 => Str::of_lossy(if unsafe { KB_SYMBOLS } { b"abc" } else { b"123" }),
        5 => Str::of_lossy(if shift { b"ABC" } else { b"^" }),
        6 => Str::of_lossy(b"space"),
        c if shift && c.is_ascii_lowercase() => Str::of_lossy(&[c.to_ascii_uppercase()]),
        c => Str::of_lossy(&[c]),
    }
}

fn draw_kb_field() {
    let d = dsp();
    let sw = unsafe { DISP_W };
    d.fill_rect(0, 0, sw, 36, 0xFFFF);
    let t = unsafe { KB_TEXT };
    let maxc = (sw - 16) / 10;
    let shown = if t.len() > maxc { t.slice(t.len() - maxc, t.len()) } else { t };
    let x = d.text(6, 8, shown, 0x0000, 3, 0xFFFF);
    d.fill_rect(x + 1, 6, 2, 24, 0x001F); // the cursor
}

fn draw_keyboard() {
    let d = dsp();
    d.fill(DARK);
    draw_kb_field();
    kb_keys(|x, y, w, h, code| {
        let fill = match code {
            2 => unsafe { TH_ON },
            3 => rgb(180, 50, 50),
            1 | 4 | 5 => GREY,
            _ => 0xFFFF,
        };
        let fg = if fill == 0xFFFF { 0x0000 } else { 0xFFFF };
        d.fill_rect(x, y, w, h, fill);
        let t = kb_label(code);
        let size = if t.len() > 1 { 2 } else { 3 };
        let cw = if size == 2 { 9 } else { 10 };
        let ch = if size == 2 { 15 } else { 20 };
        d.text(x + w / 2 - t.len() * cw / 2, y + h / 2 - ch / 2, t, fg, size, fill);
    });
}

fn modal_tap(x: i32, y: i32) {
    unsafe {
        let a = UI_MODAL_W;
        match UI_MODAL {
            1 => {
                let mut hitc: u8 = 0;
                kb_keys(|kx, ky, kw, kh, code| {
                    if x >= kx && x < kx + kw + 2 && y >= ky && y < ky + kh + 2 {
                        hitc = code;
                    }
                });
                match hitc {
                    0 => {}
                    1 => {
                        if KB_TEXT.n > 0 {
                            KB_TEXT.n -= 1;
                        }
                        draw_kb_field();
                    }
                    2 => {
                        let w = wd(a);
                        w.o.text = KB_TEXT;
                        if let Some(v) = KB_TEXT.parse_int() {
                            w.o.value = v;
                        }
                        UI_MODAL = 0;
                        redraw();
                        changed(a);
                        let w = wd(a);
                        if w.submit_slot != 0xFF {
                            w.submit_pending = true;
                            event(w.submit_slot);
                        }
                    }
                    3 => {
                        UI_MODAL = 0;
                        redraw();
                    }
                    4 => {
                        KB_SYMBOLS = !KB_SYMBOLS;
                        draw_keyboard();
                    }
                    5 => {
                        KB_SHIFT = !KB_SHIFT;
                        draw_keyboard();
                    }
                    c => {
                        let ch = if c == 6 { b' ' } else if KB_SHIFT && c.is_ascii_lowercase() { c.to_ascii_uppercase() } else { c };
                        if (KB_TEXT.n as usize) < SN {
                            KB_TEXT.d[KB_TEXT.n as usize] = ch;
                            KB_TEXT.n += 1;
                        }
                        if KB_SHIFT {
                            KB_SHIFT = false;
                            draw_keyboard();
                        } else {
                            draw_kb_field();
                        }
                    }
                }
            }
            2 => {
                let rows = (DISP_H - 40) / ROW_H;
                if y >= DISP_H - 36 {
                    UI_MODAL = 0;
                    redraw();
                    return;
                }
                let w = wd(a);
                let n = item_count(w.o.items);
                if n > rows && x >= DISP_W - 30 {
                    let up = y < rows * ROW_H / 2;
                    w.scroll = (if up { w.scroll - rows + 1 } else { w.scroll + rows - 1 }).clamp(0, (n - rows).max(0));
                    draw_select();
                    return;
                }
                let k = w.scroll + y / ROW_H;
                if k < n && y < rows * ROW_H {
                    let old = w.o.value;
                    w.o.value = k;
                    UI_MODAL = 0;
                    redraw();
                    if k != old {
                        changed(a);
                    }
                }
            }
            _ => {
                let w = *wd(a);
                let (okr, car) = dialog_buttons(&w);
                let ok = inside(okr, x, y);
                let cancel = !w.o.cancel.is_empty() && inside(car, x, y);
                if ok || cancel {
                    let wm = wd(a);
                    wm.o.value = ok as i32;
                    wm.visible = false;
                    UI_MODAL = 0;
                    redraw();
                    changed(a);
                }
            }
        }
    }
}

/// The next widget whose click / change / submit is waiting for the handler in `slot`.
fn ui_take(slot: u8, which: u8) -> Option<u8> {
    unsafe {
        for i in 0..NWID {
            let w = &mut WIDGETS[i];
            let (pending, s) = match which {
                0 => (&mut w.click_pending, w.click_slot),
                1 => (&mut w.change_pending, w.change_slot),
                _ => (&mut w.submit_pending, w.submit_slot),
            };
            if *pending && s == slot {
                *pending = false;
                return Some(i as u8);
            }
        }
    }
    None
}
pub fn ui_take_click(slot: u8) -> Option<u8> {
    ui_take(slot, 0)
}
pub fn ui_take_change(slot: u8) -> Option<u8> {
    ui_take(slot, 1)
}
pub fn ui_take_submit(slot: u8) -> Option<u8> {
    ui_take(slot, 2)
}

impl Widget {
    pub const NONE: Widget = Widget(0xFF);

    pub fn on_click(self, slot: u8) {
        wd(self.0).click_slot = slot;
    }
    pub fn on_change(self, slot: u8) {
        wd(self.0).change_slot = slot;
    }
    pub fn on_submit(self, slot: u8) {
        wd(self.0).submit_slot = slot;
    }
    pub fn value(self) -> i32 {
        wd(self.0).o.value
    }
    pub fn checked(self) -> bool {
        wd(self.0).o.value != 0
    }
    /// The text: a label's or button's text, an input's content, the chosen item of a select / list / tabs.
    pub fn text(self) -> Str {
        let w = wd(self.0);
        match w.o.kind {
            W_SELECT | W_LIST | W_TABS => item(w.o.items, w.o.value),
            _ => w.o.text,
        }
    }
    /// Sets the value from code (no onChange) and redraws only this widget.
    pub fn set_value(self, v: i32) {
        let w = wd(self.0);
        w.o.value = match w.o.kind {
            W_TOGGLE | W_CHECK | W_RADIO => (v != 0) as i32,
            _ => v.clamp(w.o.min, w.o.max),
        };
        if w.o.kind == W_RADIO && v != 0 {
            radio_clear(self.0);
        }
        if w.o.kind == W_TABS {
            ui_show(w.o.value);
        } else {
            draw(self.0);
        }
    }
    pub fn set_checked(self, b: bool) {
        self.set_value(b as i32);
    }
    pub fn set_text(self, s: Str) {
        let w = wd(self.0);
        let old_w = w.o.text.len();
        w.o.text = s;
        if w.o.kind == W_INPUT {
            if let Some(v) = s.parse_int() {
                w.o.value = v;
            }
        }
        if w.o.kind == W_LABEL && s.len() < old_w {
            erase(self.0); // a shorter text: clear the old one first
        }
        draw(self.0);
    }
    pub fn show(self) {
        let w = wd(self.0);
        w.visible = true;
        if w.o.kind == W_DIALOG {
            return self.open();
        }
        draw(self.0);
    }
    pub fn hide(self) {
        let w = wd(self.0);
        w.visible = false;
        if w.o.kind == W_DIALOG {
            if unsafe { UI_MODAL } == 3 {
                unsafe { UI_MODAL = 0 };
                redraw();
            }
            return;
        }
        erase(self.0);
    }
    pub fn visible(self) -> bool {
        wd(self.0).visible
    }
    pub fn enable(self, on: bool) {
        wd(self.0).enabled = on;
        draw(self.0);
    }
    pub fn enabled(self) -> bool {
        wd(self.0).enabled
    }
    pub fn set_color(self, c: i32) {
        wd(self.0).o.color = c;
        draw(self.0);
    }
    /// Opens a dialog, an input's keyboard or a select's list from code.
    pub fn open(self) {
        let w = wd(self.0);
        match w.o.kind {
            W_DIALOG => unsafe {
                w.visible = true;
                UI_MODAL = 3;
                UI_MODAL_W = self.0;
                draw(self.0);
            },
            W_INPUT => open_keyboard(self.0),
            W_SELECT => open_select(self.0),
            _ => {}
        }
    }
}
