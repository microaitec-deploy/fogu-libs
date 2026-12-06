
// ==== networking (runtime/esp_net.rs, ESP chips) ===============================
// Wi-Fi (station or access point) through esp-radio, the TCP/IP stack is
// smoltcp, polled at every delay / poll (rt::net_poll from extra_poll), so
// network events run as ordinary handlers. On top: TCP and UDP sockets, an
// HTTP/1.1 server and client, WebSocket server and client, an MQTT 3.1.1
// client (QoS 0) and ESP-NOW. Only compiled into programs that use them.
//
// esp-radio needs a heap and a preemptive scheduler: esp-alloc and esp-rtos
// are started by net_init() on the first network call.

extern crate alloc;
use alloc::vec::Vec;
use core::future::Future;
use core::pin::pin;
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
use esp_radio::wifi::{
    ap::AccessPointConfig, sta::StationConfig, AuthenticationMethodConfig, Config as WifiConfig, ControllerConfig,
    Interface as WifiIf, WifiController,
};
use smoltcp::iface::{Config as IfConfig, Interface as Iface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium};
use smoltcp::socket::{dhcpv4, dns, tcp, udp};
use smoltcp::wire::{DnsQueryType, EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint, Ipv4Address, Ipv4Cidr};


// ---- futures without an executor: poll until ready or a deadline ---------------

fn noop_waker() -> Waker {
    const VT: RawWakerVTable = RawWakerVTable::new(|_| RawWaker::new(core::ptr::null(), &VT), |_| {}, |_| {}, |_| {});
    unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VT)) }
}

/// Runs `f` until it completes or `ms` milliseconds pass (the radio tasks run
/// meanwhile under esp-rtos).
fn run_for<F: Future>(f: F, ms: i32) -> Option<F::Output> {
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    let mut f = pin!(f);
    let start = millis();
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return Some(v);
        }
        if millis().wrapping_sub(start) >= ms {
            return None;
        }
        // the radio tasks run on esp-rtos's time slices meanwhile
        let t = micros_u32();
        while micros_u32().wrapping_sub(t) < 1000 {}
    }
}

// ---- smoltcp device over the esp-radio interface ----------------------------------

struct Dev(WifiIf);
struct RxT(esp_radio::wifi::WifiRxToken);
struct TxT(esp_radio::wifi::WifiTxToken);

impl smoltcp::phy::RxToken for RxT {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        self.0.consume_token(|b| f(b))
    }
}
impl smoltcp::phy::TxToken for TxT {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        self.0.consume_token(len, f)
    }
}
impl Device for Dev {
    type RxToken<'a> = RxT where Self: 'a;
    type TxToken<'a> = TxT where Self: 'a;
    fn receive(&mut self, _t: smoltcp::time::Instant) -> Option<(RxT, TxT)> {
        self.0.receive().map(|(r, t)| (RxT(r), TxT(t)))
    }
    fn transmit(&mut self, _t: smoltcp::time::Instant) -> Option<TxT> {
        self.0.transmit().map(TxT)
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.max_transmission_unit = 1514;
        c.max_burst_size = Some(1);
        c.medium = Medium::Ethernet;
        c
    }
}

fn now() -> smoltcp::time::Instant {
    smoltcp::time::Instant::from_micros(us64() as i64)
}

// ---- state ------------------------------------------------------------------------

/// What a connection-table entry is.
const K_FREE: u8 = 0;
const K_TCP: u8 = 1; // a TCP stream (client or accepted)
const K_TCP_SERVER: u8 = 2;
const K_UDP: u8 = 3;
const K_HTTP_SERVER: u8 = 4;
const K_HTTP_REQ: u8 = 5; // an accepted HTTP connection
const K_WS_SERVER: u8 = 6;
const K_WS: u8 = 7; // a WebSocket (accepted or client)
const K_MQTT: u8 = 8;
const K_LISTEN: u8 = 9; // a listening socket of a server (parent)

const NC: usize = 16;

struct Conn {
    kind: u8,
    sock: Option<SocketHandle>,
    port: u16,
    /// Handler slot (0xFF: none) and the server this connection belongs to.
    slot: u8,
    parent: u8,
    /// A complete request / message / connection waits for its handler.
    ready: bool,
    /// Bytes received and not yet parsed (HTTP, WebSocket, MQTT).
    buf: Vec<u8>,
    /// WebSocket: handshake done; HTTP: response started; MQTT: CONNACK seen.
    up: bool,
    /// Client WebSocket frames are masked.
    client: bool,
    /// The last message (WebSocket / MQTT payload) and MQTT topic.
    msg: Vec<u8>,
    topic: Vec<u8>,
    /// MQTT: keep-alive (s), last packet sent (ms), packet id.
    keep: u16,
    last_tx: i32,
    pid: u16,
    /// UDP: sender of the last datagram.
    from: Option<IpEndpoint>,
}

impl Conn {
    const FREE: Conn = Conn {
        kind: K_FREE,
        sock: None,
        port: 0,
        slot: 0xFF,
        parent: 0xFF,
        ready: false,
        buf: Vec::new(),
        up: false,
        client: false,
        msg: Vec::new(),
        topic: Vec::new(),
        keep: 0,
        last_tx: 0,
        pid: 1,
        from: None,
    };
}

struct Net {
    ctrl: WifiController<'static>,
    dev: Option<Dev>,
    iface: Option<Iface>,
    sockets: SocketSet<'static>,
    dhcp: Option<SocketHandle>,
    dns: Option<SocketHandle>,
    /// 0 off, 1 station, 2 access point.
    mode: u8,
    ip: [u8; 4],
    mac: [u8; 6],
    dns_server: Option<Ipv4Address>,
    conns: [Conn; NC],
    scan: Vec<(Str, i32)>,
}

static mut NET: Option<Net> = None;
/// Bytes printed into a network call (send, write, publish…), then framed.
static mut STAGE: Vec<u8> = Vec::new();
static mut POLLING: bool = false;

fn net() -> &'static mut Net {
    net_init();
    unsafe { (*(&raw mut NET)).as_mut().unwrap() }
}

fn stage_emit(_h: u8, b: u8) {
    unsafe { (*(&raw mut STAGE)).push(b) };
}

/// Starts printing into the staging buffer (the arguments of a network call).
pub fn stage_begin() -> Saved {
    unsafe { (*(&raw mut STAGE)).clear() };
    sink_net(0)
}

fn stage_take() -> Vec<u8> {
    unsafe { core::mem::take(&mut *(&raw mut STAGE)) }
}

fn net_init() {
    unsafe {
        if (*(&raw const NET)).is_some() {
            return;
        }
        NET_EMIT = Some(stage_emit);
        rtos_start(); // the heap (the radio driver, smoltcp's buffers) and the scheduler
        let ctrl = match WifiController::new(esp_hal::peripherals::WIFI::steal(), ControllerConfig::default()) {
            Ok(c) => c,
            Err(_) => fail(E_NET, 0),
        };
        *(&raw mut NET) = Some(Net {
            ctrl,
            dev: None,
            iface: None,
            sockets: SocketSet::new(Vec::new()),
            dhcp: None,
            dns: None,
            mode: 0,
            ip: [0; 4],
            mac: [0; 6],
            dns_server: None,
            conns: [const { Conn::FREE }; NC],
            scan: Vec::new(),
        });
    }
}

fn setup_iface(n: &mut Net, wifi_if: Option<WifiIf>, static_ip: Option<[u8; 4]>) {
    // each interface can be taken once; switching back keeps the current one
    let Some(wifi_if) = wifi_if else { return };
    let mac = wifi_if.mac_address();
    n.mac = mac;
    let mut dev = Dev(wifi_if);
    let cfg = IfConfig::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    let mut iface = Iface::new(cfg, &mut dev, now());
    if let Some(ip) = static_ip {
        iface.update_ip_addrs(|a| {
            a.clear();
            let _ = a.push(IpCidr::new(IpAddress::v4(ip[0], ip[1], ip[2], ip[3]), 24));
        });
        n.ip = ip;
    } else {
        let h = n.sockets.add(dhcpv4::Socket::new());
        n.dhcp = Some(h);
    }
    n.dev = Some(dev);
    n.iface = Some(iface);
}

// ---- Wi-Fi ------------------------------------------------------------------------

fn auth(pass: &Str) -> AuthenticationMethodConfig {
    let p = core::str::from_utf8(pass.as_bytes()).unwrap_or("");
    if p.is_empty() {
        AuthenticationMethodConfig::Open
    } else {
        match p.try_into() {
            Ok(pw) => AuthenticationMethodConfig::Wpa2Personal(pw),
            Err(_) => AuthenticationMethodConfig::Open,
        }
    }
}

fn s_of(s: &Str) -> &str {
    core::str::from_utf8(s.as_bytes()).unwrap_or("")
}

/// Why the last `wifi.connect` failed (`mcu.wifi.error()`), "" after a success.
static mut WIFI_ERR: Str = Str::EMPTY;

struct StrW<'a>(&'a mut Str);
impl core::fmt::Write for StrW<'_> {
    fn write_str(&mut self, t: &str) -> core::fmt::Result {
        for &b in t.as_bytes() {
            if (self.0.n as usize) < SN {
                self.0.d[self.0.n as usize] = b;
                self.0.n += 1;
            }
        }
        Ok(())
    }
}

fn set_wifi_err(args: core::fmt::Arguments) {
    let mut e = Str::EMPTY;
    let _ = core::fmt::write(&mut StrW(&mut e), args);
    unsafe { WIFI_ERR = e };
}

pub fn wifi_error() -> Str {
    unsafe { WIFI_ERR }
}

/// `mcu.wifi.connect(ssid, password, { timeout })`: joins a network and waits
/// for an address (DHCP); false after `timeout_ms` (`mcu.wifi.error()` says why).
pub fn wifi_connect(ssid: Str, pass: Str, timeout_ms: i32) -> bool {
    let n = net();
    set_wifi_err(format_args!(""));
    let Ok(ssid_cfg) = s_of(&ssid).try_into() else {
        set_wifi_err(format_args!("invalid network name"));
        return false;
    };
    let cfg = WifiConfig::Station(StationConfig::default().with_ssid(ssid_cfg).with_authentication(auth(&pass)));
    if let Err(e) = n.ctrl.set_config(&cfg) {
        set_wifi_err(format_args!("{:?}", e));
        return false;
    }
    if n.mode != 1 {
        n.mode = 1;
        setup_iface(n, WifiIf::try_station(), None);
    }
    let start = millis();
    match run_for(n.ctrl.connect_async(), timeout_ms) {
        Some(Ok(_)) => {}
        Some(Err(esp_radio::wifi::ConnectionError::Failed(info))) => {
            set_wifi_err(format_args!("{:?}", info.reason));
            return false;
        }
        Some(Err(e)) => {
            set_wifi_err(format_args!("{:?}", e));
            return false;
        }
        None => {
            set_wifi_err(format_args!("timeout"));
            return false;
        }
    }
    // the address: DHCP through net_poll
    while millis().wrapping_sub(start) < timeout_ms {
        net_poll();
        if net().ip != [0; 4] {
            return true;
        }
        poll();
    }
    set_wifi_err(format_args!("no address (DHCP)"));
    false
}

/// `mcu.wifi.accessPoint(ssid, password)`: a network of its own at 192.168.4.1
/// (clients get 192.168.4.2… from a small DHCP server).
pub fn wifi_ap(ssid: Str, pass: Str) -> bool {
    let n = net();
    let Ok(ssid_cfg) = s_of(&ssid).try_into() else { return false };
    let cfg = WifiConfig::AccessPoint(AccessPointConfig::default().with_ssid(ssid_cfg).with_authentication(auth(&pass)));
    if n.ctrl.set_config(&cfg).is_err() {
        return false;
    }
    if n.mode != 2 {
        n.mode = 2;
        setup_iface(n, WifiIf::try_access_point(), Some([192, 168, 4, 1]));
        dhcp_server_start(n);
    }
    true
}

pub fn wifi_connected() -> bool {
    let n = net();
    match n.mode {
        1 => n.ctrl.is_connected() && n.ip != [0; 4],
        2 => true,
        _ => false,
    }
}

pub fn wifi_disconnect() {
    let n = net();
    let _ = run_for(n.ctrl.disconnect_async(), 2000);
    n.ip = [0; 4];
}

fn ip_str(ip: [u8; 4]) -> Str {
    let s = str_begin(0);
    for (i, b) in ip.iter().enumerate() {
        if i > 0 {
            emit(b'.');
        }
        print_int(*b as i32);
    }
    str_end(s)
}

pub fn wifi_ip() -> Str {
    ip_str(net().ip)
}

fn mac_str(m: &[u8; 6]) -> Str {
    let hex = b"0123456789ABCDEF";
    let mut r = Str::EMPTY;
    for (i, b) in m.iter().enumerate() {
        if i > 0 {
            r.push(b':', 0);
        }
        r.push(hex[(b >> 4) as usize], 0);
        r.push(hex[(b & 15) as usize], 0);
    }
    r
}

/// "AA:BB:CC:DD:EE:FF" → bytes.
fn parse_mac(s: &Str) -> Option<[u8; 6]> {
    let d = s.as_bytes();
    let mut m = [0u8; 6];
    let mut k = 0;
    let mut i = 0;
    while k < 6 {
        let h = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        };
        if i + 1 >= d.len() + 1 || i + 1 > d.len() {
            return None;
        }
        m[k] = h(*d.get(i)?)? << 4 | h(*d.get(i + 1)?)?;
        k += 1;
        i += 2;
        if k < 6 {
            if matches!(d.get(i), Some(b':') | Some(b'-')) {
                i += 1;
            }
        }
    }
    Some(m)
}

pub fn wifi_mac() -> Str {
    let n = net();
    if n.mode == 0 {
        // the interface is taken once: start the station side to learn the address
        let _ = n.ctrl.set_config(&WifiConfig::Station(StationConfig::default()));
        n.mode = 1;
        setup_iface(n, WifiIf::try_station(), None);
    }
    mac_str(&n.mac)
}

/// `mcu.wifi.apMac()`: the access-point interface's address. Espressif derives
/// it from the factory base address: station = base, access point = base + 1.
pub fn wifi_ap_mac() -> Str {
    let _ = wifi_mac();
    let mut m = net().mac;
    let mut i = 5;
    loop {
        let (v, carry) = m[i].overflowing_add(1);
        m[i] = v;
        if !carry || i == 0 {
            break;
        }
        i -= 1;
    }
    mac_str(&m)
}

pub fn wifi_rssi() -> i32 {
    net().ctrl.rssi().unwrap_or(0)
}

/// `mcu.wifi.scan()`: the number of networks found (names and levels with scanSsid(i) / scanRssi(i)).
pub fn wifi_scan() -> i32 {
    let n = net();
    if n.mode == 0 {
        let _ = n.ctrl.set_config(&WifiConfig::Station(StationConfig::default()));
        n.mode = 1;
        setup_iface(n, WifiIf::try_station(), None);
    }
    let cfg = esp_radio::wifi::scan::ScanConfig::default();
    n.scan.clear();
    if let Some(Ok(list)) = run_for(n.ctrl.scan_async(&cfg), 10_000) {
        for ap in list {
            n.scan.push((Str::of_lossy(ap.ssid.as_str().as_bytes()), ap.signal_strength as i32));
        }
    }
    n.scan.len() as i32
}

pub fn wifi_scan_ssid(i: i32) -> Str {
    net().scan.get(i as usize).map(|x| x.0).unwrap_or(Str::EMPTY)
}

pub fn wifi_scan_rssi(i: i32) -> i32 {
    net().scan.get(i as usize).map(|x| x.1).unwrap_or(0)
}

// ---- the stack: polled at every delay / poll ------------------------------------------

/// Runs the TCP/IP stack and the protocol state machines; marks connections
/// whose handler should run. Never re-entered.
pub fn net_poll() {
    unsafe {
        if (*(&raw const NET)).is_none() || POLLING {
            return;
        }
        POLLING = true;
    }
    let n = net();
    if let (Some(iface), Some(dev)) = (n.iface.as_mut(), n.dev.as_mut()) {
        iface.poll(now(), dev, &mut n.sockets);
        // DHCP client
        if let Some(h) = n.dhcp {
            if let Some(ev) = n.sockets.get_mut::<dhcpv4::Socket>(h).poll() {
                match ev {
                    dhcpv4::Event::Configured(c) => {
                        iface.update_ip_addrs(|a| {
                            a.clear();
                            let _ = a.push(IpCidr::Ipv4(c.address));
                        });
                        if let Some(r) = c.router {
                            let _ = iface.routes_mut().add_default_ipv4_route(r);
                        }
                        n.ip = c.address.address().octets();
                        n.dns_server = c.dns_servers.first().copied();
                    }
                    dhcpv4::Event::Deconfigured => {
                        iface.update_ip_addrs(|a| a.clear());
                        iface.routes_mut().remove_default_ipv4_route();
                        n.ip = [0; 4];
                    }
                }
            }
        }
    }
    if n.mode == 2 {
        dhcp_server_poll(n);
    }
    for i in 0..NC {
        conn_poll(n, i);
    }
    espnow_poll();
    unsafe { POLLING = false };
}

fn tcp_socket(n: &mut Net, rx: usize, tx: usize) -> SocketHandle {
    let s = tcp::Socket::new(tcp::SocketBuffer::new(alloc::vec![0; rx]), tcp::SocketBuffer::new(alloc::vec![0; tx]));
    n.sockets.add(s)
}

fn free_slot(n: &Net) -> usize {
    match n.conns.iter().position(|c| c.kind == K_FREE) {
        Some(i) => i,
        None => fail(E_NET, 0),
    }
}

fn listen_more(n: &mut Net, server: usize) {
    // one listening socket waits per server; it becomes the connection when a client arrives
    let port = n.conns[server].port;
    let i = free_slot(n);
    let h = tcp_socket(n, 2048, 2048);
    let _ = n.sockets.get_mut::<tcp::Socket>(h).listen(port);
    let c = &mut n.conns[i];
    *c = Conn::FREE;
    c.kind = K_LISTEN;
    c.sock = Some(h);
    c.port = port;
    c.parent = server as u8;
}

fn close_conn(n: &mut Net, i: usize) {
    if let Some(h) = n.conns[i].sock.take() {
        n.sockets.get_mut::<tcp::Socket>(h).abort();
        n.sockets.remove(h);
    }
    n.conns[i] = Conn::FREE;
}

fn conn_poll(n: &mut Net, i: usize) {
    let kind = n.conns[i].kind;
    match kind {
        K_LISTEN => {
            let Some(h) = n.conns[i].sock else { return };
            let s = n.sockets.get_mut::<tcp::Socket>(h);
            if s.state() == tcp::State::Established || s.may_recv() {
                let server = n.conns[i].parent as usize;
                let skind = n.conns[server].kind;
                n.conns[i].kind = match skind {
                    K_HTTP_SERVER => K_HTTP_REQ,
                    K_WS_SERVER => K_WS,
                    _ => K_TCP,
                };
                if skind == K_TCP_SERVER {
                    n.conns[i].ready = true;
                    n.conns[i].slot = n.conns[server].slot;
                    event(n.conns[server].slot);
                }
                listen_more(n, server);
            }
        }
        K_TCP => {
            let Some(h) = n.conns[i].sock else { return };
            let s = n.sockets.get_mut::<tcp::Socket>(h);
            if s.can_recv() && n.conns[i].port != 0 {
                // onData handler of a stream (port holds 1 when one is set)
                let slot = n.conns[i].parent;
                if slot != 0xFF && n.conns[i].kind == K_TCP {
                    event(slot);
                }
            }
        }
        K_UDP => {
            let Some(h) = n.conns[i].sock else { return };
            if n.sockets.get_mut::<udp::Socket>(h).can_recv() && n.conns[i].slot != 0xFF {
                event(n.conns[i].slot);
            }
        }
        K_HTTP_REQ => http_poll(n, i),
        K_WS => ws_poll(n, i),
        K_MQTT => mqtt_poll(n, i),
        _ => {}
    }
}

/// The next connection / message waiting for the handler in `slot` (for
/// handlers with a parameter).
pub fn net_take(slot: u8) -> Option<u8> {
    let n = unsafe { (*(&raw mut NET)).as_mut()? };
    for (i, c) in n.conns.iter_mut().enumerate() {
        if c.ready && c.slot == slot {
            c.ready = false;
            return Some(i as u8);
        }
    }
    None
}

/// Waits (running the stack and handlers) until `done` or `ms` pass.
fn wait_until(ms: i32, mut done: impl FnMut(&mut Net) -> bool) -> bool {
    let start = millis();
    loop {
        net_poll();
        if done(net()) {
            return true;
        }
        if millis().wrapping_sub(start) >= ms {
            return false;
        }
        poll();
    }
}

/// Sends all of `data` on a TCP socket (waiting while its buffer is full).
fn tcp_send_all(h: SocketHandle, data: &[u8]) -> bool {
    let mut off = 0;
    let start = millis();
    while off < data.len() {
        let n = net();
        let s = n.sockets.get_mut::<tcp::Socket>(h);
        if !s.may_send() {
            return false;
        }
        if let Ok(k) = s.send_slice(&data[off..]) {
            off += k;
        }
        if off < data.len() {
            if millis().wrapping_sub(start) > 10_000 {
                return false;
            }
            net_poll();
        }
    }
    net_poll();
    true
}

// ---- DNS ----------------------------------------------------------------------------

/// A dotted address, or a name resolved through the DHCP server's DNS server.
fn resolve_ip(host: &Str) -> Option<Ipv4Address> {
    let t = s_of(host);
    if let Ok(a) = t.parse::<Ipv4Address>() {
        return Some(a);
    }
    let n = net();
    let server = n.dns_server?;
    let h = match n.dns {
        Some(h) => h,
        None => {
            let h = n.sockets.add(dns::Socket::new(&[IpAddress::Ipv4(server)], Vec::new()));
            n.dns = Some(h);
            h
        }
    };
    let iface = n.iface.as_mut()?;
    let q = n.sockets.get_mut::<dns::Socket>(h).start_query(iface.context(), t, DnsQueryType::A).ok()?;
    let mut out = None;
    wait_until(5000, |n| match n.sockets.get_mut::<dns::Socket>(h).get_query_result(q) {
        Ok(list) => {
            out = list.iter().find_map(|a| match a {
                IpAddress::Ipv4(v) => Some(*v),
                #[allow(unreachable_patterns)]
                _ => None,
            });
            true
        }
        Err(dns::GetQueryResultError::Pending) => false,
        Err(_) => true,
    });
    out
}

/// `mcu.net.resolve(host)`: the address as a str, "" when unknown.
pub fn resolve(host: Str) -> Str {
    match resolve_ip(&host) {
        Some(a) => ip_str(a.octets()),
        None => Str::EMPTY,
    }
}

fn local_port() -> u16 {
    static mut NEXT: u16 = 49152;
    unsafe {
        NEXT = if NEXT >= 65000 { 49152 } else { NEXT + 1 };
        NEXT
    }
}

/// Opens a TCP connection; the index of its entry, or None.
fn tcp_open(host: &Str, port: i32, kind: u8, timeout: i32) -> Option<usize> {
    let ip = resolve_ip(host)?;
    let n = net();
    let i = free_slot(n);
    let h = tcp_socket(n, 4096, 2048);
    let iface = n.iface.as_mut()?;
    if n.sockets.get_mut::<tcp::Socket>(h).connect(iface.context(), (IpAddress::Ipv4(ip), port as u16), local_port()).is_err() {
        n.sockets.remove(h);
        return None;
    }
    let c = &mut n.conns[i];
    *c = Conn::FREE;
    c.kind = kind;
    c.sock = Some(h);
    let ok = wait_until(timeout, |n| {
        let s = n.sockets.get_mut::<tcp::Socket>(h);
        s.state() == tcp::State::Established || !s.is_open()
    });
    if !ok || net().sockets.get_mut::<tcp::Socket>(h).state() != tcp::State::Established {
        close_conn(net(), i);
        return None;
    }
    Some(i)
}

// ---- TCP --------------------------------------------------------------------------

/// A TCP stream (`mcu.net.tcpConnect`, or accepted by a server).
#[derive(Clone, Copy)]
pub struct Tcp(pub u8);

impl Tcp {
    pub const NONE: Tcp = Tcp(0xFF);

    pub fn connect(host: Str, port: i32, timeout: i32) -> Tcp {
        Tcp(tcp_open(&host, port, K_TCP, timeout).map(|i| i as u8).unwrap_or(0xFF))
    }
    fn sock(self) -> Option<SocketHandle> {
        let n = net();
        let c = n.conns.get(self.0 as usize)?;
        if c.kind == K_TCP { c.sock } else { None }
    }
    pub fn open(self) -> bool {
        match self.sock() {
            Some(h) => {
                let s = net().sockets.get_mut::<tcp::Socket>(h);
                s.may_send() || s.can_recv()
            }
            None => false,
        }
    }
    /// What `write(...)` printed (staged), sent.
    pub fn write(self, newline: bool) -> bool {
        let mut d = stage_take();
        if newline {
            d.extend_from_slice(b"\r\n");
        }
        match self.sock() {
            Some(h) => tcp_send_all(h, &d),
            None => false,
        }
    }
    pub fn available(self) -> bool {
        net_poll();
        self.sock().is_some_and(|h| net().sockets.get_mut::<tcp::Socket>(h).can_recv())
    }
    /// What has arrived (up to a bytes value), without waiting.
    pub fn read(self) -> Bytes {
        net_poll();
        let mut b = Bytes::EMPTY;
        if let Some(h) = self.sock() {
            let s = net().sockets.get_mut::<tcp::Socket>(h);
            let mut tmp = [0u8; BN];
            if let Ok(k) = s.recv_slice(&mut tmp) {
                for &x in &tmp[..k] {
                    b.d[b.n as usize] = x;
                    b.n += 1;
                }
            }
        }
        b
    }
    /// A line (without CR LF), waiting up to `timeout` ms; "" on timeout or close.
    pub fn read_line(self, timeout: i32) -> Str {
        let Some(h) = self.sock() else { return Str::EMPTY };
        let mut r = Str::EMPTY;
        let start = millis();
        loop {
            net_poll();
            let s = net().sockets.get_mut::<tcp::Socket>(h);
            let mut one = [0u8; 1];
            match s.recv_slice(&mut one) {
                Ok(1) => {
                    if one[0] == b'\n' {
                        if r.n > 0 && r.d[r.n as usize - 1] == b'\r' {
                            r.n -= 1;
                        }
                        return r;
                    }
                    if (r.n as usize) < SN {
                        r.d[r.n as usize] = one[0];
                        r.n += 1;
                    }
                    continue;
                }
                _ => {
                    if !s.can_recv() && !s.may_recv() {
                        return r;
                    }
                }
            }
            if millis().wrapping_sub(start) >= timeout {
                return r;
            }
            poll();
        }
    }
    pub fn on_data(self, slot: u8) {
        let n = net();
        if let Some(c) = n.conns.get_mut(self.0 as usize) {
            c.parent = slot;
            c.port = 1;
        }
    }
    pub fn close(self) {
        if let Some(h) = self.sock() {
            net().sockets.get_mut::<tcp::Socket>(h).close();
            let _ = wait_until(500, |n| !n.sockets.get_mut::<tcp::Socket>(h).is_open());
            close_conn(net(), self.0 as usize);
        }
    }
    pub fn peer(self) -> Str {
        match self.sock().and_then(|h| net().sockets.get_mut::<tcp::Socket>(h).remote_endpoint()) {
            Some(IpEndpoint { addr: IpAddress::Ipv4(a), .. }) => ip_str(a.octets()),
            _ => Str::EMPTY,
        }
    }
}

/// `mcu.net.tcpListen(port, (conn) => …)`.
pub fn tcp_listen(port: i32, slot: u8) {
    server(port, K_TCP_SERVER, slot);
}

fn server(port: i32, kind: u8, slot: u8) -> usize {
    let n = net();
    let i = free_slot(n);
    let c = &mut n.conns[i];
    *c = Conn::FREE;
    c.kind = kind;
    c.port = port as u16;
    c.slot = slot;
    listen_more(n, i);
    i
}

// ---- UDP --------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct Udp(pub u8);

impl Udp {
    pub const NONE: Udp = Udp(0xFF);

    pub fn bind(port: i32) -> Udp {
        let n = net();
        let i = free_slot(n);
        let s = udp::Socket::new(
            udp::PacketBuffer::new(alloc::vec![udp::PacketMetadata::EMPTY; 8], alloc::vec![0; 2048]),
            udp::PacketBuffer::new(alloc::vec![udp::PacketMetadata::EMPTY; 8], alloc::vec![0; 2048]),
        );
        let h = n.sockets.add(s);
        let p = if port > 0 { port as u16 } else { local_port() };
        let _ = n.sockets.get_mut::<udp::Socket>(h).bind(IpListenEndpoint { addr: None, port: p });
        let c = &mut n.conns[i];
        *c = Conn::FREE;
        c.kind = K_UDP;
        c.sock = Some(h);
        c.port = p;
        Udp(i as u8)
    }
    fn sock(self) -> SocketHandle {
        match net().conns.get(self.0 as usize).and_then(|c| if c.kind == K_UDP { c.sock } else { None }) {
            Some(h) => h,
            None => fail(E_NET, 0),
        }
    }
    /// Sends what `sendTo(host, port, ...)` printed.
    pub fn send_to(self, host: Str, port: i32) -> bool {
        let d = stage_take();
        let h = self.sock();
        let Some(ip) = (if s_of(&host) == "255.255.255.255" { Some(Ipv4Address::BROADCAST) } else { resolve_ip(&host) }) else { return false };
        let ok = net().sockets.get_mut::<udp::Socket>(h).send_slice(&d, (IpAddress::Ipv4(ip), port as u16)).is_ok();
        net_poll();
        ok
    }
    pub fn available(self) -> bool {
        net_poll();
        net().sockets.get_mut::<udp::Socket>(self.sock()).can_recv()
    }
    /// The next datagram (empty when none); `from()` / `fromPort()` tell who sent it.
    pub fn read(self) -> Bytes {
        net_poll();
        let h = self.sock();
        let mut tmp = [0u8; 1500];
        let mut b = Bytes::EMPTY;
        if let Ok((k, meta)) = net().sockets.get_mut::<udp::Socket>(h).recv_slice(&mut tmp) {
            net().conns[self.0 as usize].from = Some(meta.endpoint);
            for &x in tmp[..k].iter().take(BN) {
                b.d[b.n as usize] = x;
                b.n += 1;
            }
        }
        b
    }
    pub fn from(self) -> Str {
        match net().conns[self.0 as usize].from {
            Some(IpEndpoint { addr: IpAddress::Ipv4(a), .. }) => ip_str(a.octets()),
            _ => Str::EMPTY,
        }
    }
    pub fn from_port(self) -> i32 {
        net().conns[self.0 as usize].from.map(|e| e.port as i32).unwrap_or(0)
    }
    pub fn on_receive(self, slot: u8) {
        let i = self.0 as usize;
        let _ = self.sock();
        net().conns[i].slot = slot;
    }
}

// ---- a small DHCP server for the access point (192.168.4.2…) ------------------------

static mut DHCPD: Option<SocketHandle> = None;
static mut DHCP_LEASES: [[u8; 6]; 8] = [[0; 6]; 8];

fn dhcp_server_start(n: &mut Net) {
    let s = udp::Socket::new(
        udp::PacketBuffer::new(alloc::vec![udp::PacketMetadata::EMPTY; 4], alloc::vec![0; 1200]),
        udp::PacketBuffer::new(alloc::vec![udp::PacketMetadata::EMPTY; 4], alloc::vec![0; 1200]),
    );
    let h = n.sockets.add(s);
    let _ = n.sockets.get_mut::<udp::Socket>(h).bind(67);
    unsafe { DHCPD = Some(h) };
}

fn dhcp_server_poll(n: &mut Net) {
    let Some(h) = (unsafe { DHCPD }) else { return };
    let mut req = [0u8; 600];
    let Ok((len, _)) = n.sockets.get_mut::<udp::Socket>(h).recv_slice(&mut req) else { return };
    if len < 240 || req[0] != 1 || req[236..240] != [99, 130, 83, 99] {
        return;
    }
    // message type (option 53)
    let mut kind = 0;
    let mut i = 240;
    while i + 1 < len && req[i] != 255 {
        if req[i] == 0 {
            i += 1;
            continue;
        }
        let l = req[i + 1] as usize;
        if req[i] == 53 && l >= 1 {
            kind = req[i + 2];
        }
        i += 2 + l;
    }
    let reply = match kind {
        1 => 2, // DISCOVER → OFFER
        3 => 5, // REQUEST → ACK
        _ => return,
    };
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&req[28..34]);
    let leases = unsafe { &mut *(&raw mut DHCP_LEASES) };
    let k = match leases.iter().position(|m| *m == mac) {
        Some(k) => k,
        None => {
            let k = leases.iter().position(|m| *m == [0; 6]).unwrap_or(0);
            leases[k] = mac;
            k
        }
    };
    let yiaddr = [192, 168, 4, 2 + k as u8];
    let mut r = alloc::vec![0u8; 240];
    r[0] = 2;
    r[1] = 1;
    r[2] = 6;
    r[4..8].copy_from_slice(&req[4..8]); // xid
    r[10..12].copy_from_slice(&req[10..12]); // flags
    r[16..20].copy_from_slice(&yiaddr);
    r[20..24].copy_from_slice(&[192, 168, 4, 1]);
    r[28..44].copy_from_slice(&req[28..44]);
    r[236..240].copy_from_slice(&[99, 130, 83, 99]);
    r.extend_from_slice(&[53, 1, reply, 54, 4, 192, 168, 4, 1, 51, 4, 0, 1, 81, 128, 1, 4, 255, 255, 255, 0, 3, 4, 192, 168, 4, 1, 6, 4, 192, 168, 4, 1, 255]);
    let _ = n.sockets.get_mut::<udp::Socket>(h).send_slice(&r, (IpAddress::Ipv4(Ipv4Address::BROADCAST), 68));
}

// ---- HTTP server ------------------------------------------------------------------

/// `mcu.http.serve(port, (req) => …)`.
pub fn http_serve(port: i32, slot: u8) {
    server(port, K_HTTP_SERVER, slot);
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    (0..=h.len() - n.len()).find(|&i| &h[i..i + n.len()] == n)
}

/// The value of header `name` (case-insensitive) in a header block.
fn header_of<'a>(head: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    for line in head.split(|&c| c == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(c) = line.iter().position(|&x| x == b':') {
            if line[..c].eq_ignore_ascii_case(name) {
                let mut v = &line[c + 1..];
                while v.first() == Some(&b' ') {
                    v = &v[1..];
                }
                return Some(v);
            }
        }
    }
    None
}

fn content_length(head: &[u8]) -> usize {
    header_of(head, b"content-length").and_then(|v| core::str::from_utf8(v).ok()?.trim().parse().ok()).unwrap_or(0)
}

/// Reads what arrived on connection `i` into its buffer; false when closed.
fn pull(n: &mut Net, i: usize) -> bool {
    let Some(h) = n.conns[i].sock else { return false };
    let s = n.sockets.get_mut::<tcp::Socket>(h);
    let mut tmp = [0u8; 512];
    while s.can_recv() {
        match s.recv_slice(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(k) => {
                if n.conns[i].buf.len() < 8192 {
                    n.conns[i].buf.extend_from_slice(&tmp[..k]);
                }
            }
        }
    }
    s.is_open()
}

fn http_poll(n: &mut Net, i: usize) {
    if n.conns[i].ready || n.conns[i].up {
        return;
    }
    if !pull(n, i) {
        close_conn(n, i);
        return;
    }
    let buf = &n.conns[i].buf;
    if let Some(e) = find(buf, b"\r\n\r\n") {
        if buf.len() >= e + 4 + content_length(&buf[..e]) {
            let server = n.conns[i].parent as usize;
            n.conns[i].ready = true;
            n.conns[i].slot = n.conns[server].slot;
            event(n.conns[server].slot);
        }
    }
}

/// A request to `mcu.http.serve`'s handler.
#[derive(Clone, Copy)]
pub struct Req(pub u8);

impl Req {
    pub const NONE: Req = Req(0xFF);

    fn c(self) -> &'static mut Conn {
        match net().conns.get_mut(self.0 as usize) {
            Some(c) if c.kind == K_HTTP_REQ => c,
            _ => fail(E_NET, 0),
        }
    }
    fn line(self) -> &'static [u8] {
        let b = &self.c().buf;
        let e = find(b, b"\r\n").unwrap_or(b.len());
        &b[..e]
    }
    fn target(self) -> &'static [u8] {
        let l = self.line();
        let a = l.iter().position(|&c| c == b' ').map(|p| p + 1).unwrap_or(l.len());
        let rest = &l[a..];
        let b = rest.iter().position(|&c| c == b' ').unwrap_or(rest.len());
        &rest[..b]
    }
    pub fn method(self) -> Str {
        let l = self.line();
        Str::of_lossy(&l[..l.iter().position(|&c| c == b' ').unwrap_or(0)])
    }
    pub fn path(self) -> Str {
        let t = self.target();
        Str::of_lossy(&t[..t.iter().position(|&c| c == b'?').unwrap_or(t.len())])
    }
    /// The value of query parameter `name` ("" when absent), %-decoded.
    pub fn query(self, name: Str) -> Str {
        let t = self.target();
        let Some(q) = t.iter().position(|&c| c == b'?') else { return Str::EMPTY };
        query_value(&t[q + 1..], name.as_bytes())
    }
    pub fn header(self, name: Str) -> Str {
        let b = &self.c().buf;
        let e = find(b, b"\r\n\r\n").unwrap_or(b.len());
        Str::of_lossy(header_of(&b[..e], name.as_bytes()).unwrap_or(b""))
    }
    pub fn body(self) -> Str {
        let b = &self.c().buf;
        match find(b, b"\r\n\r\n") {
            Some(e) => Str::of_lossy(&b[e + 4..]),
            None => Str::EMPTY,
        }
    }
    /// A form field of an urlencoded body.
    pub fn form(self, name: Str) -> Str {
        let b = &self.c().buf;
        match find(b, b"\r\n\r\n") {
            Some(e) => query_value(&b[e + 4..], name.as_bytes()),
            None => Str::EMPTY,
        }
    }
    /// Sends the response: what was printed into the call is the body.
    pub fn respond(self, status: i32, ctype: &'static [u8]) {
        let body = stage_take();
        let c = self.c();
        let Some(h) = c.sock else { return };
        c.up = true;
        let mut head: Vec<u8> = Vec::new();
        let saved = sink_net(0);
        unsafe { (*(&raw mut STAGE)).clear() };
        print_p(crate::pstr!(b"HTTP/1.1 "));
        print_int(status);
        print_p(match status {
            200 => crate::pstr!(b" OK"),
            201 => crate::pstr!(b" Created"),
            204 => crate::pstr!(b" No Content"),
            301 | 302 => crate::pstr!(b" Found"),
            400 => crate::pstr!(b" Bad Request"),
            404 => crate::pstr!(b" Not Found"),
            _ => crate::pstr!(b" Status"),
        });
        print_p(crate::pstr!(b"\r\nContent-Type: "));
        print_p(ctype);
        print_p(crate::pstr!(b"\r\nContent-Length: "));
        print_int(body.len() as i32);
        print_p(crate::pstr!(b"\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n\r\n"));
        sink_end(saved);
        head.extend_from_slice(&stage_take());
        head.extend_from_slice(&body);
        tcp_send_all(h, &head);
        net().sockets.get_mut::<tcp::Socket>(h).close();
    }
}

fn hexval(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    }
}

fn query_value(q: &[u8], name: &[u8]) -> Str {
    for part in q.split(|&c| c == b'&') {
        let (k, v) = match part.iter().position(|&c| c == b'=') {
            Some(p) => (&part[..p], &part[p + 1..]),
            None => (part, &b""[..]),
        };
        if k == name {
            let mut r = Str::EMPTY;
            let mut i = 0;
            while i < v.len() && (r.n as usize) < SN {
                let c = match v[i] {
                    b'+' => b' ',
                    b'%' if i + 2 < v.len() + 0 || i + 2 <= v.len() - 1 => {
                        i += 2;
                        hexval(v[i - 1]) << 4 | hexval(v[i])
                    }
                    c => c,
                };
                r.d[r.n as usize] = c;
                r.n += 1;
                i += 1;
            }
            return r;
        }
    }
    Str::EMPTY
}

/// Frees answered requests (their sockets close after the response is sent).
fn reap(n: &mut Net) {
    for i in 0..NC {
        if n.conns[i].kind == K_HTTP_REQ && n.conns[i].up {
            if let Some(h) = n.conns[i].sock {
                let s = n.sockets.get_mut::<tcp::Socket>(h);
                if !s.is_open() || s.state() == tcp::State::TimeWait {
                    n.sockets.remove(h);
                    n.conns[i] = Conn::FREE;
                }
            }
        }
    }
}

/// After an HTTP handler: answers 204 when the handler did not, frees closed requests.
pub fn http_done(r: Req) {
    if let Some(c) = net().conns.get(r.0 as usize) {
        if c.kind == K_HTTP_REQ && !c.up {
            stage_take();
            r.respond(204, crate::pstr!(b"text/plain"));
        }
    }
    reap(net());
}

// ---- HTTP client ------------------------------------------------------------------

/// A response of `mcu.http.get` / `post`: status and the start of the body.
#[derive(Clone, Copy)]
pub struct Resp {
    status: i32,
    body: Str,
    bytes: Bytes,
}

impl Resp {
    pub const NONE: Resp = Resp { status: 0, body: Str::EMPTY, bytes: Bytes::EMPTY };
    pub fn status(self) -> i32 {
        self.status
    }
    pub fn ok(self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn text(self) -> Str {
        self.body
    }
    pub fn body(self) -> Bytes {
        self.bytes
    }
}

/// "http://host:port/path" → (host, port, path).
fn split_url(url: &[u8], default_port: u16) -> Option<(Str, u16, &[u8])> {
    let rest = if let Some(p) = find(url, b"://") { &url[p + 3..] } else { url };
    let slash = rest.iter().position(|&c| c == b'/').unwrap_or(rest.len());
    let hostport = &rest[..slash];
    let path: &[u8] = if slash < rest.len() { &rest[slash..] } else { b"/" };
    let (host, port) = match hostport.iter().position(|&c| c == b':') {
        Some(c) => (&hostport[..c], core::str::from_utf8(&hostport[c + 1..]).ok()?.parse().ok()?),
        None => (hostport, default_port),
    };
    Some((Str::of_lossy(host), port, path))
}

/// `mcu.http.get(url)` / `post(url, ...body, { type })`: method 0 GET, 1 POST.
pub fn http_request(url: Str, post: bool, ctype: Str, timeout: i32) -> Resp {
    let body = stage_take();
    let mut r = Resp::NONE;
    let u = url.as_bytes();
    if u.starts_with(b"https") {
        return r; // no TLS
    }
    let Some((host, port, path)) = split_url(u, 80) else { return r };
    let Some(i) = tcp_open(&host, port as i32, K_TCP, timeout) else { return r };
    let h = net().conns[i].sock.unwrap();
    let mut q: Vec<u8> = Vec::new();
    q.extend_from_slice(if post { b"POST " } else { b"GET " });
    q.extend_from_slice(path);
    q.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    q.extend_from_slice(host.as_bytes());
    q.extend_from_slice(b"\r\nUser-Agent: fogu-mcu\r\nConnection: close\r\n");
    if post {
        q.extend_from_slice(b"Content-Type: ");
        q.extend_from_slice(if ctype.len() > 0 { ctype.as_bytes() } else { b"text/plain" });
        q.extend_from_slice(b"\r\nContent-Length: ");
        let mut num = [0u8; 10];
        let mut k = num.len();
        let mut v = body.len();
        loop {
            k -= 1;
            num[k] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        q.extend_from_slice(&num[k..]);
        q.extend_from_slice(b"\r\n");
    }
    q.extend_from_slice(b"\r\n");
    q.extend_from_slice(&body);
    if !tcp_send_all(h, &q) {
        close_conn(net(), i);
        return r;
    }
    // read until the server closes, or the declared length arrived
    wait_until(timeout, |n| {
        let open = pull(n, i);
        let b = &n.conns[i].buf;
        if let Some(e) = find(b, b"\r\n\r\n") {
            let cl = header_of(&b[..e], b"content-length").is_some();
            if cl && b.len() >= e + 4 + content_length(&b[..e]) {
                return true;
            }
        }
        !open
    });
    let b = core::mem::take(&mut net().conns[i].buf);
    close_conn(net(), i);
    if b.len() > 12 && b.starts_with(b"HTTP/") {
        r.status = core::str::from_utf8(&b[9..12]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    }
    if let Some(e) = find(&b, b"\r\n\r\n") {
        let raw = &b[e + 4..];
        let chunked = header_of(&b[..e], b"transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case(b"chunked"));
        let dechunked;
        let body: &[u8] = if chunked {
            dechunked = dechunk(raw);
            &dechunked
        } else {
            raw
        };
        r.body = Str::of_lossy(body);
        for &x in body.iter().take(BN) {
            r.bytes.d[r.bytes.n as usize] = x;
            r.bytes.n += 1;
        }
    }
    r
}

/// A `Transfer-Encoding: chunked` body: hex size, CR LF, data, CR LF, …, 0.
fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(e) = find(raw, b"\r\n") else { break };
        let size_txt = core::str::from_utf8(&raw[..e]).unwrap_or("0");
        let size = usize::from_str_radix(size_txt.split(';').next().unwrap_or("0").trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = e + 2;
        let end = (start + size).min(raw.len());
        out.extend_from_slice(&raw[start..end]);
        if end + 2 > raw.len() {
            break;
        }
        raw = &raw[end + 2..];
    }
    out
}

// ---- WebSocket ------------------------------------------------------------------------

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for i in 0..5 {
        out[4 * i..4 * i + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

fn base64(data: &[u8]) -> Vec<u8> {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = Vec::new();
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        o.push(T[(b[0] >> 2) as usize]);
        o.push(T[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize]);
        o.push(if c.len() > 1 { T[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] } else { b'=' });
        o.push(if c.len() > 2 { T[(b[2] & 63) as usize] } else { b'=' });
    }
    o
}

/// A WebSocket frame (FIN, opcode); client frames are masked.
fn ws_frame(op: u8, data: &[u8], masked: bool) -> Vec<u8> {
    let mut f = Vec::with_capacity(data.len() + 14);
    f.push(0x80 | op);
    let m = if masked { 0x80 } else { 0 };
    if data.len() < 126 {
        f.push(m | data.len() as u8);
    } else if data.len() < 65536 {
        f.push(m | 126);
        f.extend_from_slice(&(data.len() as u16).to_be_bytes());
    } else {
        f.push(m | 127);
        f.extend_from_slice(&(data.len() as u64).to_be_bytes());
    }
    if masked {
        let key = (micros_u32() ^ 0x5A5A_1234).to_be_bytes();
        f.extend_from_slice(&key);
        f.extend(data.iter().enumerate().map(|(i, &b)| b ^ key[i & 3]));
    } else {
        f.extend_from_slice(data);
    }
    f
}

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC11B65";

fn ws_poll(n: &mut Net, i: usize) {
    if n.conns[i].ready {
        return;
    }
    let open = pull(n, i);
    let Some(h) = n.conns[i].sock else { return };
    if !n.conns[i].up {
        let b = &n.conns[i].buf;
        let Some(e) = find(b, b"\r\n\r\n") else {
            if !open {
                close_conn(n, i);
            }
            return;
        };
        if n.conns[i].client {
            // the server's 101 answer
            if !b.starts_with(b"HTTP/1.1 101") {
                close_conn(n, i);
                return;
            }
        } else {
            let Some(key) = header_of(&b[..e], b"sec-websocket-key") else {
                close_conn(n, i);
                return;
            };
            let mut k = key.to_vec();
            k.extend_from_slice(WS_GUID);
            let acc = base64(&sha1(&k));
            let mut r: Vec<u8> = Vec::new();
            r.extend_from_slice(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ");
            r.extend_from_slice(&acc);
            r.extend_from_slice(b"\r\n\r\n");
            let _ = n.sockets.get_mut::<tcp::Socket>(h).send_slice(&r);
        }
        n.conns[i].buf.drain(..e + 4);
        n.conns[i].up = true;
    }
    // one complete frame?
    let b = &n.conns[i].buf;
    if b.len() >= 2 {
        let op = b[0] & 15;
        let masked = b[1] & 0x80 != 0;
        let mut len = (b[1] & 0x7F) as usize;
        let mut p = 2;
        if len == 126 && b.len() >= 4 {
            len = u16::from_be_bytes([b[2], b[3]]) as usize;
            p = 4;
        } else if len == 127 && b.len() >= 10 {
            len = u64::from_be_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]) as usize;
            p = 10;
        }
        let key_at = p;
        if masked {
            p += 4;
        }
        if b.len() >= p + len {
            let mut payload: Vec<u8> = b[p..p + len].to_vec();
            if masked {
                let key = [b[key_at], b[key_at + 1], b[key_at + 2], b[key_at + 3]];
                for (j, x) in payload.iter_mut().enumerate() {
                    *x ^= key[j & 3];
                }
            }
            n.conns[i].buf.drain(..p + len);
            match op {
                0x8 => {
                    let _ = n.sockets.get_mut::<tcp::Socket>(h).send_slice(&ws_frame(0x8, &[], n.conns[i].client));
                    n.sockets.get_mut::<tcp::Socket>(h).close();
                }
                0x9 => {
                    let _ = n.sockets.get_mut::<tcp::Socket>(h).send_slice(&ws_frame(0xA, &payload, n.conns[i].client));
                }
                0x1 | 0x2 | 0x0 => {
                    n.conns[i].msg = payload;
                    let slot = if n.conns[i].parent != 0xFF && !n.conns[i].client {
                        n.conns[n.conns[i].parent as usize].slot
                    } else {
                        n.conns[i].slot
                    };
                    if slot != 0xFF {
                        n.conns[i].ready = true;
                        n.conns[i].slot = slot;
                        event(slot);
                    }
                }
                _ => {}
            }
        }
    }
    if !open && n.conns[i].buf.is_empty() {
        close_conn(n, i);
    }
}

/// A WebSocket connection (accepted by `mcu.websocket.listen`, or a client).
#[derive(Clone, Copy)]
pub struct Ws(pub u8);

/// `mcu.websocket.listen(port, (ws) => …)`: the handler runs for every message.
#[derive(Clone, Copy)]
pub struct WsServer(pub u8);

impl WsServer {
    pub const NONE: WsServer = WsServer(0xFF);
    pub fn listen(port: i32, slot: u8) -> WsServer {
        WsServer(server(port, K_WS_SERVER, slot) as u8)
    }
    /// Sends what was printed to every connected client; the number of clients.
    pub fn send(self) -> i32 {
        let d = stage_take();
        let f = ws_frame(0x1, &d, false);
        let n = net();
        let mut k = 0;
        for i in 0..NC {
            if n.conns[i].kind == K_WS && n.conns[i].up && n.conns[i].parent == self.0 && !n.conns[i].client {
                if let Some(h) = n.conns[i].sock {
                    if n.sockets.get_mut::<tcp::Socket>(h).send_slice(&f).is_ok() {
                        k += 1;
                    }
                }
            }
        }
        net_poll();
        k
    }
    pub fn clients(self) -> i32 {
        net().conns.iter().filter(|c| c.kind == K_WS && c.up && c.parent == self.0 && !c.client).count() as i32
    }
}

impl Ws {
    pub const NONE: Ws = Ws(0xFF);

    /// `mcu.websocket.connect("ws://host:port/path")`.
    pub fn connect(url: Str, timeout: i32) -> Ws {
        let u = url.as_bytes();
        let Some((host, port, path)) = split_url(u, 80) else { return Ws::NONE };
        let path = path.to_vec();
        let Some(i) = tcp_open(&host, port as i32, K_WS, timeout) else { return Ws::NONE };
        let n = net();
        n.conns[i].client = true;
        let h = n.conns[i].sock.unwrap();
        let mut key_raw = [0u8; 16];
        for (j, x) in key_raw.iter_mut().enumerate() {
            *x = (micros_u32() >> (j % 4 * 8)) as u8 ^ (j as u8 * 37);
        }
        let mut q: Vec<u8> = Vec::new();
        q.extend_from_slice(b"GET ");
        q.extend_from_slice(&path);
        q.extend_from_slice(b" HTTP/1.1\r\nHost: ");
        q.extend_from_slice(host.as_bytes());
        q.extend_from_slice(b"\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: ");
        q.extend_from_slice(&base64(&key_raw));
        q.extend_from_slice(b"\r\n\r\n");
        tcp_send_all(h, &q);
        if !wait_until(timeout, |n| n.conns[i].kind != K_WS || n.conns[i].up) || net().conns[i].kind != K_WS {
            if net().conns[i].kind == K_WS {
                close_conn(net(), i); // no answer in time: free the entry and its socket
            }
            return Ws::NONE;
        }
        Ws(i as u8)
    }
    fn c(self) -> Option<&'static mut Conn> {
        match net().conns.get_mut(self.0 as usize) {
            Some(c) if c.kind == K_WS => Some(c),
            _ => None,
        }
    }
    pub fn open(self) -> bool {
        self.c().is_some_and(|c| c.up)
    }
    pub fn send(self) -> bool {
        let d = stage_take();
        let Some(c) = self.c() else { return false };
        let f = ws_frame(0x1, &d, c.client);
        match c.sock {
            Some(h) => tcp_send_all(h, &f),
            None => false,
        }
    }
    /// The current message.
    pub fn text(self) -> Str {
        self.c().map(|c| Str::of_lossy(&c.msg)).unwrap_or(Str::EMPTY)
    }
    pub fn data(self) -> Bytes {
        let mut b = Bytes::EMPTY;
        if let Some(c) = self.c() {
            for &x in c.msg.iter().take(BN) {
                b.d[b.n as usize] = x;
                b.n += 1;
            }
        }
        b
    }
    pub fn on_message(self, slot: u8) {
        if let Some(c) = self.c() {
            c.slot = slot;
        }
    }
    pub fn close(self) {
        if let Some(c) = self.c() {
            if let Some(h) = c.sock {
                let _ = net().sockets.get_mut::<tcp::Socket>(h).send_slice(&ws_frame(0x8, &[], c.client));
                net_poll();
            }
            close_conn(net(), self.0 as usize);
        }
    }
}

/// For handlers with a parameter: the client's message was taken by the
/// handler; a message handler of a client is called without one.
pub fn ws_ready(i: u8) {
    if let Some(c) = net().conns.get_mut(i as usize) {
        c.ready = false;
    }
}

// ---- MQTT 3.1.1 client (QoS 0) ------------------------------------------------------------

fn mqtt_str(v: &mut Vec<u8>, s: &[u8]) {
    v.extend_from_slice(&(s.len() as u16).to_be_bytes());
    v.extend_from_slice(s);
}

fn mqtt_packet(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut p = alloc::vec![kind];
    let mut len = body.len();
    loop {
        let mut b = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            b |= 0x80;
        }
        p.push(b);
        if len == 0 {
            break;
        }
    }
    p.extend_from_slice(body);
    p
}

/// A connection to an MQTT broker; in a subscription handler it also holds the message.
#[derive(Clone, Copy)]
pub struct Mqtt(pub u8);

/// Subscriptions: (filter, handler slot) per client.
static mut SUBS: Vec<(u8, Vec<u8>, u8)> = Vec::new();

fn topic_matches(filter: &[u8], topic: &[u8]) -> bool {
    let mut f = filter.split(|&c| c == b'/');
    let mut t = topic.split(|&c| c == b'/');
    loop {
        match (f.next(), t.next()) {
            (Some(b"#"), _) => return true,
            (Some(b"+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn mqtt_poll(n: &mut Net, i: usize) {
    if n.conns[i].ready {
        return;
    }
    let open = pull(n, i);
    let Some(h) = n.conns[i].sock else { return };
    let b = &n.conns[i].buf;
    if b.len() >= 2 {
        // remaining length
        let mut len = 0usize;
        let mut mul = 1;
        let mut p = 1;
        let mut complete = false;
        while p < b.len() && p < 5 {
            len += (b[p] & 127) as usize * mul;
            mul *= 128;
            p += 1;
            if b[p - 1] & 128 == 0 {
                complete = true;
                break;
            }
        }
        if complete && b.len() >= p + len {
            let kind = b[0] >> 4;
            let body: Vec<u8> = b[p..p + len].to_vec();
            let flags = b[0] & 15;
            n.conns[i].buf.drain(..p + len);
            match kind {
                2 => n.conns[i].up = body.get(1) == Some(&0), // CONNACK
                3 => {
                    // PUBLISH
                    if body.len() >= 2 {
                        let tl = u16::from_be_bytes([body[0], body[1]]) as usize;
                        let mut q = 2 + tl;
                        if flags & 6 != 0 {
                            q += 2; // packet id (QoS 1/2: acknowledged below)
                            if body.len() >= q {
                                let ack = mqtt_packet(0x40, &body[q - 2..q]);
                                let _ = n.sockets.get_mut::<tcp::Socket>(h).send_slice(&ack);
                            }
                        }
                        if body.len() >= q {
                            let topic = body[2..2 + tl].to_vec();
                            let subs = unsafe { &*(&raw const SUBS) };
                            if let Some(&(_, _, slot)) = subs.iter().find(|(c, f, _)| *c as usize == i && topic_matches(f, &topic)) {
                                n.conns[i].topic = topic;
                                n.conns[i].msg = body[q..].to_vec();
                                n.conns[i].ready = true;
                                n.conns[i].slot = slot;
                                event(slot);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // keep-alive
    let keep = n.conns[i].keep as i32 * 1000;
    if n.conns[i].up && keep > 0 && millis().wrapping_sub(n.conns[i].last_tx) > keep / 2 {
        let _ = n.sockets.get_mut::<tcp::Socket>(h).send_slice(&[0xC0, 0]);
        n.conns[i].last_tx = millis();
    }
    if !open {
        n.conns[i].up = false;
    }
}

impl Mqtt {
    pub const NONE: Mqtt = Mqtt(0xFF);

    /// `mcu.mqtt.connect("mqtt://host:1883", { clientId, username, password, keepAlive })`.
    pub fn connect(url: Str, client_id: Str, user: Str, pass: Str, keep: i32, timeout: i32) -> Mqtt {
        let Some((host, port, _)) = split_url(url.as_bytes(), 1883) else { return Mqtt::NONE };
        let Some(i) = tcp_open(&host, port as i32, K_MQTT, timeout) else { return Mqtt::NONE };
        let mut body: Vec<u8> = Vec::new();
        mqtt_str(&mut body, b"MQTT");
        body.push(4); // 3.1.1
        let mut flags = 0x02; // clean session
        if user.len() > 0 {
            flags |= 0x80;
        }
        if pass.len() > 0 {
            flags |= 0x40;
        }
        body.push(flags);
        body.extend_from_slice(&(keep.clamp(0, 65535) as u16).to_be_bytes());
        if client_id.len() > 0 {
            mqtt_str(&mut body, client_id.as_bytes());
        } else {
            let id = mac_str(&net().mac);
            let mut c = b"fogu-".to_vec();
            c.extend(id.as_bytes().iter().filter(|&&x| x != b':'));
            mqtt_str(&mut body, &c);
        }
        if user.len() > 0 {
            mqtt_str(&mut body, user.as_bytes());
        }
        if pass.len() > 0 {
            mqtt_str(&mut body, pass.as_bytes());
        }
        let n = net();
        n.conns[i].keep = keep.clamp(0, 65535) as u16;
        n.conns[i].last_tx = millis();
        let h = n.conns[i].sock.unwrap();
        tcp_send_all(h, &mqtt_packet(0x10, &body));
        if !wait_until(timeout, |n| n.conns[i].up || n.conns[i].kind != K_MQTT) || !net().conns[i].up {
            close_conn(net(), i);
            return Mqtt::NONE;
        }
        Mqtt(i as u8)
    }
    fn c(self) -> Option<&'static mut Conn> {
        match net().conns.get_mut(self.0 as usize) {
            Some(c) if c.kind == K_MQTT => Some(c),
            _ => None,
        }
    }
    pub fn connected(self) -> bool {
        self.c().is_some_and(|c| c.up)
    }
    /// Publishes what was printed (QoS 0).
    pub fn publish(self, topic: Str, retain: bool) -> bool {
        let d = stage_take();
        let Some(c) = self.c() else { return false };
        let mut body: Vec<u8> = Vec::new();
        mqtt_str(&mut body, topic.as_bytes());
        body.extend_from_slice(&d);
        c.last_tx = millis();
        match c.sock {
            Some(h) => tcp_send_all(h, &mqtt_packet(0x30 | retain as u8, &body)),
            None => false,
        }
    }
    pub fn subscribe(self, filter: Str, slot: u8) -> bool {
        let Some(c) = self.c() else { return false };
        c.pid = c.pid.wrapping_add(1).max(1);
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(&c.pid.to_be_bytes());
        mqtt_str(&mut body, filter.as_bytes());
        body.push(0); // QoS 0
        unsafe { (*(&raw mut SUBS)).push((self.0, filter.as_bytes().to_vec(), slot)) };
        c.last_tx = millis();
        match c.sock {
            Some(h) => tcp_send_all(h, &mqtt_packet(0x82, &body)),
            None => false,
        }
    }
    pub fn topic(self) -> Str {
        self.c().map(|c| Str::of_lossy(&c.topic)).unwrap_or(Str::EMPTY)
    }
    pub fn text(self) -> Str {
        self.c().map(|c| Str::of_lossy(&c.msg)).unwrap_or(Str::EMPTY)
    }
    pub fn data(self) -> Bytes {
        let mut b = Bytes::EMPTY;
        if let Some(c) = self.c() {
            for &x in c.msg.iter().take(BN) {
                b.d[b.n as usize] = x;
                b.n += 1;
            }
        }
        b
    }
    pub fn close(self) {
        if let Some(c) = self.c() {
            if let Some(h) = c.sock {
                let _ = net().sockets.get_mut::<tcp::Socket>(h).send_slice(&[0xE0, 0]);
                net_poll();
            }
            close_conn(net(), self.0 as usize);
        }
    }
}

// ---- ESP-NOW ------------------------------------------------------------------------

static mut ESPNOW: Option<esp_radio::esp_now::EspNow> = None;
static mut NOW_SLOT: u8 = 0xFF;
static mut NOW_MSG: Vec<u8> = Vec::new();
static mut NOW_FROM: [u8; 6] = [0; 6];
static mut NOW_RSSI: i32 = 0;
static mut NOW_READY: bool = false;

fn espnow() -> &'static mut esp_radio::esp_now::EspNow {
    match unsafe { (*(&raw mut ESPNOW)).as_mut() } {
        Some(e) => e,
        None => fail(E_NET, 0),
    }
}

/// `mcu.espnow.start({ channel })`: ESP-NOW (works next to a station connection,
/// on the access point's channel).
#[derive(Clone, Copy)]
pub struct EspNow(pub u8);

impl EspNow {
    pub const NONE: EspNow = EspNow(0xFF);

    pub fn start(channel: i32) -> EspNow {
        let n = net();
        if n.mode == 0 {
            let _ = n.ctrl.set_config(&WifiConfig::Station(StationConfig::default()));
            n.mode = 1;
            setup_iface(n, WifiIf::try_station(), None);
        }
        unsafe {
            if (*(&raw const ESPNOW)).is_none() {
                let e = n.ctrl.esp_now();
                if channel > 0 {
                    let _ = e.set_channel(channel as u8);
                }
                *(&raw mut ESPNOW) = Some(e);
            }
        }
        EspNow(0)
    }
    fn peer(mac: [u8; 6]) -> esp_radio::esp_now::PeerInfo {
        esp_radio::esp_now::PeerInfo {
            interface: esp_radio::esp_now::EspNowWifiInterface::Station,
            peer_address: mac,
            lmk: None,
            channel: None,
            encrypt: false,
        }
    }
    pub fn add_peer(self, mac: Str) -> bool {
        let Some(m) = parse_mac(&mac) else { return false };
        let e = espnow();
        e.peer_exists(&m) || e.add_peer(Self::peer(m)).is_ok()
    }
    pub fn remove_peer(self, mac: Str) -> bool {
        let Some(m) = parse_mac(&mac) else { return false };
        espnow().remove_peer(&m).is_ok()
    }
    /// Sends what was printed to `mac` (a peer: added on the way); true when delivered.
    pub fn send(self, mac: Str) -> bool {
        let d = stage_take();
        let Some(m) = parse_mac(&mac) else { return false };
        self.send_to(m, &d)
    }
    pub fn broadcast(self) -> bool {
        let d = stage_take();
        self.send_to(esp_radio::esp_now::BROADCAST_ADDRESS, &d)
    }
    fn send_to(self, m: [u8; 6], d: &[u8]) -> bool {
        let e = espnow();
        if !e.peer_exists(&m) {
            let _ = e.add_peer(Self::peer(m));
        }
        match e.send(&m, &d[..d.len().min(250)]) {
            Ok(w) => w.wait().is_ok(),
            Err(_) => false,
        }
    }
    pub fn on_receive(self, slot: u8) {
        unsafe { NOW_SLOT = slot };
    }
    pub fn from(self) -> Str {
        mac_str(unsafe { &*(&raw const NOW_FROM) })
    }
    pub fn text(self) -> Str {
        Str::of_lossy(unsafe { &*(&raw const NOW_MSG) })
    }
    pub fn data(self) -> Bytes {
        let mut b = Bytes::EMPTY;
        for &x in unsafe { (*(&raw const NOW_MSG)).iter().take(BN) } {
            b.d[b.n as usize] = x;
            b.n += 1;
        }
        b
    }
    pub fn rssi(self) -> i32 {
        unsafe { NOW_RSSI }
    }
}

fn espnow_poll() {
    unsafe {
        if NOW_SLOT == 0xFF || NOW_READY {
            return;
        }
        let Some(e) = (*(&raw mut ESPNOW)).as_mut() else { return };
        if let Some(r) = e.receive() {
            *(&raw mut NOW_MSG) = r.data().to_vec();
            NOW_FROM = r.info.src_address;
            NOW_RSSI = r.info.rx_control.rssi as i32;
            NOW_READY = true;
            event(NOW_SLOT);
        }
    }
}

/// ESP-NOW messages are taken one at a time by the handler.
pub fn espnow_take(slot: u8) -> Option<u8> {
    unsafe {
        if NOW_READY && slot == NOW_SLOT {
            NOW_READY = false;
            return Some(0);
        }
    }
    None
}
