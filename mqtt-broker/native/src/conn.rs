//! Listeners (TCP, TLS, WebSocket, secure WebSocket) and the task serving one
//! client connection.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value as J, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

use crate::broker::{self, Broker, Delivery, EV_AUTH, EV_CONNECT, EV_DISCONNECT, EV_INTERCEPT, EV_PUBLISH, EV_SUBSCRIBE, EV_UNSUBSCRIBE, Msg, Out, Rule, Session, Sink, lock};
use crate::codec::{self, Connect, Packet, Props, Will};

pub trait Rw: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Rw for T {}

/// A client's byte stream: raw (TCP or TLS) or WebSocket binary frames.
pub enum Io {
    Raw(Box<dyn Rw>),
    Ws(Box<WebSocketStream<Box<dyn Rw>>>),
}

impl Io {
    /// Appends what arrives to `buf`; Ok(0) at the end of the stream.
    async fn read(&mut self, buf: &mut Vec<u8>, tmp: &mut [u8]) -> io::Result<usize> {
        match self {
            Io::Raw(s) => {
                let n = s.read(tmp).await?;
                buf.extend_from_slice(&tmp[..n]);
                Ok(n)
            }
            Io::Ws(ws) => loop {
                match ws.next().await {
                    None => return Ok(0),
                    Some(Err(e)) => return Err(io::Error::other(e.to_string())),
                    Some(Ok(Message::Binary(b))) => {
                        if b.is_empty() {
                            continue;
                        }
                        buf.extend_from_slice(&b);
                        return Ok(b.len());
                    }
                    Some(Ok(Message::Close(_))) => return Ok(0),
                    Some(Ok(Message::Text(_))) => return Err(io::Error::other("text frame on an MQTT WebSocket")),
                    Some(Ok(_)) => continue,
                }
            },
        }
    }

    async fn write(&mut self, data: &[u8]) -> io::Result<()> {
        match self {
            Io::Raw(s) => {
                s.write_all(data).await?;
                s.flush().await
            }
            Io::Ws(ws) => ws.send(Message::Binary(data.to_vec().into())).await.map_err(|e| io::Error::other(e.to_string())),
        }
    }

    async fn close(&mut self) {
        match self {
            Io::Raw(s) => {
                let _ = s.shutdown().await;
            }
            Io::Ws(ws) => {
                let _ = ws.close(None).await;
            }
        }
    }
}

// ===================================================================
// listeners
// ===================================================================

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Tcp,
    Tls,
    Ws,
    Wss,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Tcp => "tcp",
            Kind::Tls => "tls",
            Kind::Ws => "ws",
            Kind::Wss => "wss",
        }
    }
}

pub fn tls_acceptor(cert: &str, key: &str) -> Result<TlsAcceptor, String> {
    use tokio_rustls::rustls;
    let certs: Vec<_> = rustls_pemfile::certs(&mut io::BufReader::new(std::fs::File::open(cert).map_err(|e| format!("cannot read the certificate {}: {}", cert, e))?))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("invalid certificate {}: {}", cert, e))?;
    if certs.is_empty() {
        return Err(format!("no certificate in {}", cert));
    }
    let key = rustls_pemfile::private_key(&mut io::BufReader::new(std::fs::File::open(key).map_err(|e| format!("cannot read the key {}: {}", key, e))?))
        .map_err(|e| format!("invalid key {}: {}", key, e))?
        .ok_or_else(|| format!("no private key in {}", key))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("TLS: {}", e))?;
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

/// Binds (synchronously, so errors come back to `start`) and spawns the accept loop.
pub fn listen(b: &Arc<Broker>, kind: Kind, addr: &str, tls: Option<TlsAcceptor>) -> Result<String, String> {
    let l = crate::rt().block_on(TcpListener::bind(addr)).map_err(|e| format!("cannot listen on {} ({}): {}", addr, kind.name(), e))?;
    let local = l.local_addr().map(|a| a.to_string()).unwrap_or_else(|_| addr.to_string());
    let b2 = b.clone();
    let h = crate::rt().spawn(async move {
        let mut stop = b2.stop.subscribe();
        loop {
            tokio::select! {
                r = l.accept() => match r {
                    Ok((s, peer)) => {
                        let _ = s.set_nodelay(true);
                        let b3 = b2.clone();
                        let tls = tls.clone();
                        b3.live_conns.fetch_add(1, Ordering::SeqCst);
                        tokio::spawn(async move {
                            let b4 = b3.clone();
                            accept(b3, s, peer.to_string(), kind, tls).await;
                            b4.live_conns.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                },
                _ = stop.changed() => break,
            }
        }
    });
    lock(&b.listeners).push(h);
    lock(&b.addrs).push((kind.name().to_string(), local.clone()));
    Ok(local)
}

async fn accept(b: Arc<Broker>, s: TcpStream, peer: String, kind: Kind, tls: Option<TlsAcceptor>) {
    let hs = Duration::from_secs(10);
    let stream: Box<dyn Rw> = match (&kind, tls) {
        (Kind::Tls | Kind::Wss, Some(acc)) => match tokio::time::timeout(hs, acc.accept(s)).await {
            Ok(Ok(t)) => Box::new(t),
            _ => return,
        },
        _ => Box::new(s),
    };
    let io = match kind {
        Kind::Tcp | Kind::Tls => Io::Raw(stream),
        Kind::Ws | Kind::Wss => {
            // answer the "mqtt" subprotocol browsers ask for
            let cb = |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
                let wants = req.headers().get("Sec-WebSocket-Protocol").and_then(|v| v.to_str().ok()).unwrap_or("");
                if let Some(p) = wants.split(',').map(str::trim).find(|p| p.eq_ignore_ascii_case("mqtt") || p.eq_ignore_ascii_case("mqttv3.1")) {
                    resp.headers_mut().insert("Sec-WebSocket-Protocol", p.parse().unwrap());
                }
                Ok(resp)
            };
            match tokio::time::timeout(hs, tokio_tungstenite::accept_hdr_async(stream, cb)).await {
                Ok(Ok(ws)) => Io::Ws(Box::new(ws)),
                _ => return,
            }
        }
    };
    serve(b, io, peer, kind.name()).await;
}

// ===================================================================
// one connection
// ===================================================================

/// Reads one complete packet (used for CONNECT).
async fn read_packet(io: &mut Io, buf: &mut Vec<u8>, tmp: &mut [u8], max: usize) -> Result<Option<Packet>, codec::Error> {
    loop {
        if let Some(n) = codec::frame_len(buf, max)? {
            let p = codec::parse(&buf[..n], 0)?;
            buf.drain(..n);
            return Ok(Some(p));
        }
        match io.read(buf, tmp).await {
            Ok(0) | Err(_) => return Ok(None),
            Ok(_) => {}
        }
    }
}

struct Inflight {
    d: Delivery,
    /// waiting for PUBCOMP (PUBREC received)
    released: bool,
}

struct Conn {
    b: Arc<Broker>,
    id: u64,
    client: String,
    user: Option<String>,
    rule: Option<Rule>,
    level: u8,
    v5: bool,
    out: Vec<u8>,
    next_pid: u16,
    inflight: HashMap<u16, Inflight>,
    waiting: VecDeque<Delivery>,
    receive_max: usize,
    client_max_packet: usize,
    qos2_in: HashSet<u16>,
    aliases: HashMap<u16, String>,
    will: Option<Will>,
    /// a clean DISCONNECT (no will)
    normal: bool,
    expiry: u32,
    close_code: Option<u8>,
    reason: String,
}

impl Conn {
    fn send(&mut self, d: Delivery) {
        if d.msg.expired() {
            return;
        }
        if d.qos > 0 && self.inflight.len() >= self.receive_max {
            self.waiting.push_back(d);
            return;
        }
        let pid = if d.qos > 0 { self.alloc_pid() } else { 0 };
        self.write_publish(&d, pid, false);
        if d.qos > 0 {
            self.inflight.insert(pid, Inflight { d, released: false });
        }
    }

    fn write_publish(&mut self, d: &Delivery, pid: u16, dup: bool) {
        let props = if self.v5 && (!d.msg.props.is_empty() || !d.sub_ids.is_empty() || d.msg.expires.is_some()) { Some(d.msg.props_now(&d.sub_ids)) } else { None };
        let start = self.out.len();
        codec::publish(&mut self.out, self.v5, &d.msg.topic, &d.msg.payload, d.qos, d.retain, dup, pid, props.as_ref());
        if self.out.len() - start > self.client_max_packet {
            // too large for this client (MQTT 5 maximum packet size): dropped
            self.out.truncate(start);
            self.b.stats.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn alloc_pid(&mut self) -> u16 {
        loop {
            self.next_pid = self.next_pid.wrapping_add(1);
            if self.next_pid == 0 {
                self.next_pid = 1;
            }
            if !self.inflight.contains_key(&self.next_pid) {
                return self.next_pid;
            }
        }
    }

    fn pump_waiting(&mut self) {
        while self.inflight.len() < self.receive_max {
            match self.waiting.pop_front() {
                Some(d) => self.send(d),
                None => break,
            }
        }
    }

    fn fail(&mut self, code: u8, reason: &str) {
        self.close_code = Some(code);
        self.reason = reason.to_string();
    }

    /// Handles one packet; Err(()) ends the connection.
    async fn handle(&mut self, p: Packet) -> Result<(), ()> {
        match p {
            Packet::Publish(mut p) => {
                if self.v5 {
                    if let Some(a) = p.props.topic_alias {
                        if a == 0 || a > ALIAS_MAX {
                            self.fail(0x94, "topic alias invalid");
                            return Err(());
                        }
                        if p.topic.is_empty() {
                            match self.aliases.get(&a) {
                                Some(t) => p.topic = t.clone(),
                                None => {
                                    self.fail(0x82, "unknown topic alias");
                                    return Err(());
                                }
                            }
                        } else {
                            self.aliases.insert(a, p.topic.clone());
                        }
                    }
                }
                if !codec::valid_topic(&p.topic) {
                    self.fail(0x90, "topic name invalid");
                    return Err(());
                }
                if p.qos == 2 && self.qos2_in.contains(&p.pid) {
                    codec::ack(&mut self.out, self.v5, codec::PUBREC, p.pid, 0);
                    return Ok(());
                }
                let allowed = broker::may_publish(&self.rule, self.user.as_deref(), &self.client, &p.topic);
                let mut code = if allowed { 0 } else { 0x87 };
                if allowed && self.b.events.on(EV_INTERCEPT) {
                    let ev = json!({ "type": "intercept", "clientId": self.client, "username": self.user, "topic": p.topic, "payload": crate::payload_json(&p.payload), "qos": p.qos, "retain": p.retain });
                    if let Some(ans) = self.b.events.ask(ev, self.b.cfg.hook_timeout).await {
                        match &ans {
                            J::Bool(false) => code = 0x87,
                            J::Object(m) => {
                                if let Some(t) = m.get("topic").and_then(J::as_str) {
                                    if codec::valid_topic(t) {
                                        p.topic = t.to_string();
                                    }
                                }
                                if let Some(pl) = m.get("payload") {
                                    if let Ok(b) = crate::bytes_of(pl, "intercept payload") {
                                        p.payload = b;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if code == 0 {
                    if self.b.events.on(EV_PUBLISH) {
                        self.b.events.push(json!({ "type": "publish", "clientId": self.client, "topic": p.topic, "payload": crate::payload_json(&p.payload), "qos": p.qos, "retain": p.retain }));
                    }
                    let expires = p.props.expiry.map(|s| Instant::now() + Duration::from_secs(s as u64));
                    let pid = p.pid;
                    let qos = p.qos;
                    let topic = p.topic;
                    self.b.publish(Msg { topic, payload: p.payload, qos, retain: p.retain, props: p.props.message_only(), from: self.client.clone(), expires });
                    if qos == 2 {
                        self.qos2_in.insert(pid);
                    }
                }
                match p.qos {
                    1 => codec::ack(&mut self.out, self.v5, codec::PUBACK, p.pid, code),
                    2 => codec::ack(&mut self.out, self.v5, codec::PUBREC, p.pid, code),
                    _ => {}
                }
            }
            Packet::Ack(kind, pid, code) => match kind {
                codec::PUBACK => {
                    self.inflight.remove(&pid);
                    self.pump_waiting();
                }
                codec::PUBREC => {
                    if code >= 0x80 {
                        self.inflight.remove(&pid);
                        self.pump_waiting();
                    } else {
                        if let Some(f) = self.inflight.get_mut(&pid) {
                            f.released = true;
                        }
                        codec::ack(&mut self.out, self.v5, codec::PUBREL, pid, if self.inflight.contains_key(&pid) || !self.v5 { 0 } else { 0x92 });
                    }
                }
                codec::PUBCOMP => {
                    self.inflight.remove(&pid);
                    self.pump_waiting();
                }
                codec::PUBREL => {
                    let known = self.qos2_in.remove(&pid);
                    codec::ack(&mut self.out, self.v5, codec::PUBCOMP, pid, if known || !self.v5 { 0 } else { 0x92 });
                }
                _ => {}
            },
            Packet::Subscribe { pid, filters, sub_id, .. } => {
                let mut codes = Vec::new();
                let mut retained = Vec::new();
                let mut ok_filters = Vec::new();
                {
                    let mut st = lock(&self.b.st);
                    for (f, opts) in &filters {
                        let (group, real) = match codec::split_shared(f) {
                            Ok(x) if codec::valid_filter(&x.1) => x,
                            _ => {
                                codes.push(if self.v5 { 0x8F } else { 0x80 });
                                continue;
                            }
                        };
                        if group.is_some() && opts.no_local && self.v5 {
                            codes.push(0x82);
                            continue;
                        }
                        if !broker::may_subscribe(&self.rule, self.user.as_deref(), &self.client, &real) {
                            codes.push(if self.v5 { 0x87 } else { 0x80 });
                            continue;
                        }
                        match self.b.subscribe(&mut st, &self.client, f, *opts, sub_id) {
                            Some(r) => {
                                retained.extend(r);
                                codes.push(opts.qos);
                                ok_filters.push(json!({ "filter": f, "qos": opts.qos }));
                            }
                            None => codes.push(if self.v5 { 0x8F } else { 0x80 }),
                        }
                    }
                }
                codec::suback(&mut self.out, self.v5, codec::SUBACK, pid, &codes);
                for d in retained {
                    self.b.stats.messages_out.fetch_add(1, Ordering::Relaxed);
                    self.send(d);
                }
                if self.b.events.on(EV_SUBSCRIBE) {
                    let denied: Vec<&String> = filters.iter().zip(&codes).filter(|(_, c)| **c >= 0x80).map(|((f, _), _)| f).collect();
                    self.b.events.push(json!({ "type": "subscribe", "clientId": self.client, "filters": ok_filters, "denied": denied }));
                }
            }
            Packet::Unsubscribe { pid, filters } => {
                let mut codes = Vec::new();
                {
                    let mut st = lock(&self.b.st);
                    for f in &filters {
                        let had = self.b.unsubscribe(&mut st, &self.client, f);
                        codes.push(if had { 0 } else { 0x11 });
                    }
                }
                codec::suback(&mut self.out, self.v5, codec::UNSUBACK, pid, &codes);
                if self.b.events.on(EV_UNSUBSCRIBE) {
                    self.b.events.push(json!({ "type": "unsubscribe", "clientId": self.client, "filters": filters }));
                }
            }
            Packet::PingReq => codec::pingresp(&mut self.out),
            Packet::Disconnect { code, session_expiry } => {
                if let Some(e) = session_expiry {
                    self.expiry = e;
                }
                // MQTT 5 code 0x04: disconnect, but publish the will
                self.normal = code != 0x04;
                self.reason = if code == 0 { "client disconnected".into() } else { format!("client disconnected (0x{:02x})", code) };
                return Err(());
            }
            Packet::Connect(_) => {
                self.fail(0x82, "second CONNECT");
                return Err(());
            }
            Packet::Auth => {
                self.fail(0x8C, "enhanced authentication is not supported");
                return Err(());
            }
        }
        Ok(())
    }
}

const ALIAS_MAX: u16 = 64;

async fn check_auth(b: &Arc<Broker>, c: &Connect, peer: &str) -> bool {
    let user = c.username.as_deref();
    let pass = c.password.as_deref();
    if let Some(u) = user
        && let Some(want) = b.cfg.users.get(u)
    {
        return pass == Some(want.as_bytes());
    }
    if b.events.on(EV_AUTH) {
        let ev = json!({
            "type": "auth", "clientId": c.client_id, "username": user,
            "password": pass.map(|p| String::from_utf8_lossy(p).into_owned()), "address": peer,
        });
        return matches!(b.events.ask(ev, b.cfg.hook_timeout).await, Some(J::Bool(true)));
    }
    user.is_none() && b.cfg.allow_anonymous
}

pub async fn serve(b: Arc<Broker>, mut io: Io, peer: String, transport: &'static str) {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = vec![0u8; 16 * 1024];
    let max = b.cfg.max_packet;
    let first = tokio::time::timeout(Duration::from_secs(10), read_packet(&mut io, &mut buf, &mut tmp, max)).await;
    let mut c = match first {
        Ok(Ok(Some(Packet::Connect(c)))) => *c,
        Ok(Err(e)) if e.code == 0x84 => {
            // unsupported protocol version: 3.1.1-style CONNACK code 1
            let mut out = Vec::new();
            codec::connack(&mut out, false, false, 1, &Props::default());
            let _ = io.write(&out).await;
            return;
        }
        _ => return,
    };
    let v5 = c.level == 5;
    let mut out = Vec::new();
    let refuse = |code5: u8, code3: u8| -> Vec<u8> {
        let mut o = Vec::new();
        codec::connack(&mut o, v5, false, if v5 { code5 } else { code3 }, &Props::default());
        o
    };
    // client id
    let mut assigned = None;
    if c.client_id.is_empty() {
        if !v5 && !c.clean {
            let _ = io.write(&refuse(0x85, 2)).await;
            b.stats.rejected.fetch_add(1, Ordering::Relaxed);
            return;
        }
        c.client_id = format!("auto-{:x}{:04x}", broker::now_ms(), b.conn_id() & 0xffff);
        assigned = Some(c.client_id.clone());
    }
    if c.client_id.starts_with("$inline") {
        let _ = io.write(&refuse(0x85, 2)).await;
        b.stats.rejected.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if !check_auth(&b, &c, &peer).await {
        let _ = io.write(&refuse(if c.username.is_some() || c.password.is_some() { 0x86 } else { 0x87 }, if c.username.is_some() { 4 } else { 5 })).await;
        b.stats.rejected.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if b.closed.load(Ordering::SeqCst) {
        let _ = io.write(&refuse(0x88, 3)).await;
        return;
    }
    let rule = b.cfg.rule_for(c.username.as_deref());
    if let Some(w) = &c.will
        && (!codec::valid_topic(&w.topic) || !broker::may_publish(&rule, c.username.as_deref(), &c.client_id, &w.topic))
    {
        let _ = io.write(&refuse(if codec::valid_topic(&w.topic) { 0x87 } else { 0x90 }, 5)).await;
        b.stats.rejected.fetch_add(1, Ordering::Relaxed);
        return;
    }

    // attach the session (taking it over from an older connection)
    let id = b.conn_id();
    let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
    let expiry = if v5 { c.props.session_expiry.unwrap_or(0) } else if c.clean { 0 } else { u32::MAX };
    let attached = {
        let mut st = lock(&b.st);
        let connected = st.sessions.values().filter(|s| matches!(s.sink, Some(Sink::Net(_)))).count();
        let taking_over = matches!(st.sessions.get(&c.client_id).and_then(|s| s.sink.as_ref()), Some(Sink::Net(_)));
        if connected >= b.cfg.max_clients && !taking_over {
            None
        } else {
        if let Some(Sink::Net(old)) = st.sessions.get(&c.client_id).and_then(|s| s.sink.as_ref()) {
            let _ = old.send(Out::Kick(0x8E));
        }
        if c.clean {
            b.drop_session(&mut st, &c.client_id);
        }
        let present = st.sessions.contains_key(&c.client_id);
        let s = st.sessions.entry(c.client_id.clone()).or_insert_with(|| Session::new(&c.client_id));
        s.conn_id = id;
        s.sink = Some(Sink::Net(tx));
        s.expiry = expiry;
        s.gone_at = None;
        s.username = c.username.clone();
        s.version = c.level;
        s.address = peer.clone();
        s.transport = transport;
        s.since = broker::now_ms();
        let pending: Vec<Delivery> = s.pending.drain(..).collect();
        Some((present, pending))
        }
    };
    let Some((present, pending)) = attached else {
        let _ = io.write(&refuse(0x97, 3)).await;
        b.stats.rejected.fetch_add(1, Ordering::Relaxed);
        return;
    };
    b.stats.connections.fetch_add(1, Ordering::Relaxed);
    let mut props = Props::default();
    let mut keep_alive = c.keep_alive;
    if v5 {
        props.assigned_id = assigned;
        props.topic_alias_max = Some(ALIAS_MAX);
        props.retain_available = Some(1);
        props.wildcard_available = Some(1);
        props.sub_id_available = Some(1);
        props.shared_available = Some(1);
        props.max_packet = Some(max as u32);
        if b.cfg.max_keep_alive > 0 && (keep_alive == 0 || keep_alive > b.cfg.max_keep_alive) {
            keep_alive = b.cfg.max_keep_alive;
            props.server_keep_alive = Some(keep_alive);
        }
    }
    codec::connack(&mut out, v5, present, 0, &props);
    if b.events.on(EV_CONNECT) {
        b.events.push(json!({
            "type": "connect", "clientId": c.client_id, "username": c.username, "address": peer,
            "transport": transport, "version": c.level, "clean": c.clean, "keepAlive": keep_alive, "sessionPresent": present,
        }));
    }

    let mut conn = Conn {
        b: b.clone(),
        id,
        client: c.client_id.clone(),
        user: c.username.clone(),
        rule,
        level: c.level,
        v5,
        out,
        next_pid: 0,
        inflight: HashMap::new(),
        waiting: VecDeque::new(),
        receive_max: if v5 { c.props.receive_max.unwrap_or(65535).max(1) as usize } else { 65535 },
        client_max_packet: c.props.max_packet.map(|m| m as usize).unwrap_or(usize::MAX),
        qos2_in: HashSet::new(),
        aliases: HashMap::new(),
        will: c.will.take(),
        normal: false,
        expiry,
        close_code: None,
        reason: "connection closed".into(),
    };
    for d in pending {
        conn.send(d);
    }

    let ka = if keep_alive > 0 { Some(Duration::from_millis(keep_alive as u64 * 1500)) } else { None };
    let mut deadline = ka.map(|d| tokio::time::Instant::now() + d);
    let mut stop = b.stop.subscribe();
    let mut kicked = None;
    enum Ev {
        Read(io::Result<usize>),
        Out(Option<Out>),
        Timeout,
        Stop,
    }
    'outer: loop {
        // the complete packets already received (also those that came with CONNECT)
        let mut off = 0;
        loop {
            let n = match codec::frame_len(&buf[off..], max) {
                Ok(Some(n)) => n,
                Ok(None) => break,
                Err(e) => {
                    conn.fail(e.code, &e.msg);
                    break 'outer;
                }
            };
            let p = codec::parse(&buf[off..off + n], conn.level);
            off += n;
            match p {
                Ok(p) => {
                    if conn.handle(p).await.is_err() {
                        break 'outer;
                    }
                }
                Err(e) => {
                    conn.fail(e.code, &e.msg);
                    break 'outer;
                }
            }
        }
        if off > 0 {
            buf.drain(..off);
        }
        if !conn.out.is_empty() {
            let data = std::mem::take(&mut conn.out);
            b.stats.bytes_out.fetch_add(data.len() as u64, Ordering::Relaxed);
            if io.write(&data).await.is_err() {
                conn.reason = "write failed".into();
                break;
            }
            conn.out = data;
            conn.out.clear();
        }
        let ev = tokio::select! {
            r = io.read(&mut buf, &mut tmp) => Ev::Read(r),
            o = rx.recv() => Ev::Out(o),
            _ = async { match deadline { Some(d) => tokio::time::sleep_until(d).await, None => std::future::pending().await } } => Ev::Timeout,
            _ = stop.changed() => Ev::Stop,
        };
        match ev {
            Ev::Read(Ok(0)) | Ev::Read(Err(_)) => {
                conn.reason = "connection lost".into();
                break;
            }
            Ev::Read(Ok(n)) => {
                b.stats.bytes_in.fetch_add(n as u64, Ordering::Relaxed);
                if let Some(d) = ka {
                    deadline = Some(tokio::time::Instant::now() + d);
                }
            }
            Ev::Out(Some(Out::Deliver(d))) => {
                conn.send(d);
                // batch whatever else is queued into the same write
                let mut n = 0;
                while n < 1024 {
                    match rx.try_recv() {
                        Ok(Out::Deliver(d)) => conn.send(d),
                        Ok(Out::Kick(code)) => {
                            kicked = Some(code);
                            break;
                        }
                        Err(_) => break,
                    }
                    n += 1;
                }
                if kicked.is_some() {
                    break;
                }
            }
            Ev::Out(Some(Out::Kick(code))) => {
                kicked = Some(code);
                break;
            }
            Ev::Out(None) => break,
            Ev::Timeout => {
                conn.fail(0x8D, "keep-alive timeout");
                conn.reason = "keep-alive timeout".into();
                break;
            }
            Ev::Stop => {
                kicked = Some(0x8B);
                break;
            }
        }
    }
    if let Some(code) = kicked {
        conn.close_code = Some(code);
        conn.reason = match code {
            0x8E => "session taken over".into(),
            0x8B => "server shutting down".into(),
            0x98 => "kicked".into(),
            _ => format!("closed by the broker (0x{:02x})", code),
        };
    }
    // a last DISCONNECT to MQTT 5 clients, then close
    if v5 && let Some(code) = conn.close_code {
        codec::disconnect(&mut conn.out, code, Some(&conn.reason));
    }
    if !conn.out.is_empty() {
        let data = std::mem::take(&mut conn.out);
        let _ = tokio::time::timeout(Duration::from_secs(1), io.write(&data)).await;
    }
    let _ = tokio::time::timeout(Duration::from_millis(200), io.close()).await;

    // the session: kept (with the unacknowledged messages) or dropped
    let will = if conn.normal { None } else { conn.will.take() };
    {
        let mut st = lock(&b.st);
        let mine = st.sessions.get(&conn.client).is_some_and(|s| s.conn_id == conn.id);
        if mine {
            if conn.expiry == 0 {
                b.drop_session(&mut st, &conn.client);
            } else if let Some(s) = st.sessions.get_mut(&conn.client) {
                s.sink = None;
                s.conn_id = 0;
                s.expiry = conn.expiry;
                s.gone_at = Some(Instant::now());
                let mut keep: Vec<Delivery> = conn.inflight.drain().map(|(_, f)| f.d).collect();
                keep.extend(conn.waiting.drain(..));
                for d in keep.into_iter().rev() {
                    s.pending.push_front(d);
                }
            }
        }
    }
    let will_sent = will.is_some();
    if let Some(w) = will {
        let expires = w.props.expiry.map(|s| Instant::now() + Duration::from_secs(s as u64));
        b.publish(Msg { topic: w.topic, payload: w.payload, qos: w.qos, retain: w.retain, props: w.props.message_only(), from: conn.client.clone(), expires });
    }
    if b.events.on(EV_DISCONNECT) {
        b.events.push(json!({ "type": "disconnect", "clientId": conn.client, "username": conn.user, "reason": conn.reason, "will": will_sent }));
    }
}
