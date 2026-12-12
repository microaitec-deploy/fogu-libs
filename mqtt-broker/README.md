# mqtt-broker

An **MQTT broker that runs inside your Fogu program**. Start it with one call,
and devices, browsers and other services can connect over TCP, TLS, WebSocket
or secure WebSocket using MQTT 3.1, 3.1.1 or 5.0. Your program can publish
and subscribe directly, without a socket, through the **inline client**. It
can also decide who connects and what they may do with users, ACLs and hooks,
and it reads the broker's state with `stats()`, `clients()` and `retained()`.

Use it when you would otherwise run Mosquitto next to your program: an IoT
gateway, a home-automation hub, a test broker for device firmware, a
dashboard backend, or a bridge between MQTT devices and an HTTP API. One
process does all of it, with no separate broker to install or configure.

## Quick start

```sh
fogu add mqtt-broker
```

```fogu
import mqttd from "mqtt-broker"

let b = mqttd.start({ tcp: "127.0.0.1:1883" })?
print("listening on", b.url)
let sub = b.subscribe("hello/#")?
b.publish("hello/world", "hi from the broker")?
const msg = sub.next(1s)
print(msg.topic, msg.payload)
b.close()
```

Declare a broker, an inline client or a subscription with `let`: its methods change it, and since
Fogu 0.8.9 a `const` freezes the value it holds.

Output (`examples/quickstart.fg`):

```text
listening on mqtt://127.0.0.1:1883
hello/world hi from the broker
```

To keep it running for real clients, replace `b.close()` with
`Fogu.signal.wait()`, which serves until Ctrl+C. Any MQTT client can then
connect, for example `mosquitto_sub -h 127.0.0.1 -t '#' -v`.

## Examples

Each example is a runnable file in [`examples/`](examples/). Run it from the
library folder with `fogu examples/<file>`. Examples that would normally serve
forever take a `--demo` flag: they start the broker on a free port, exchange
some messages, print what happened and stop. All the outputs below come from
real runs.

| # | File | Shows |
| --- | --- | --- |
| 1 | [01-minimal-broker.fg](examples/01-minimal-broker.fg) | a broker for any MQTT client |
| 2 | [02-inline-pubsub.fg](examples/02-inline-pubsub.fg) | publish/subscribe from the program itself |
| 3 | [03-auth-acl.fg](examples/03-auth-acl.fg) | users, passwords, per-topic ACL |
| 4 | [04-hooks.fg](examples/04-hooks.fg) | `authorize`, `intercept`, events |
| 5 | [05-retained-and-will.fg](examples/05-retained-and-will.fg) | retained values, device presence with wills |
| 6 | [06-websocket-browser.fg](examples/06-websocket-browser.fg) | WebSocket listener + browser page (MQTT.js) |
| 7 | [07-http-bridge.fg](examples/07-http-bridge.fg) | REST API that publishes and returns last values |
| 8 | [08-sensor-dashboard.fg](examples/08-sensor-dashboard.fg) | aggregate many topics into one summary |
| 9 | [09-sensor-simulator.fg](examples/09-sensor-simulator.fg) | everything together: ACL, hooks, simulator, stats |
| 10 | [10-throughput.fg](examples/10-throughput.fg) | batching for throughput |

`examples/_client.fg` is a small MQTT client that the examples run in a
separate process (see [hooks](#4-authorize-and-intercept-hooks)), and
`examples/_run.fg` starts it.

### 1. A minimal broker

This is the broker on its own: it listens on port 1883, and any MQTT client
can use it.

```fogu
import mqttd from "mqtt-broker"
import mqtt from "fogu:mqtt"

const demo = Fogu.args.contains("--demo")
let addr = "0.0.0.0:1883"          // every interface, the standard MQTT port
if demo {
    addr = "127.0.0.1:0"           // port 0: any free port (b.port tells which)
}
let b = mqttd.start({ tcp: addr })?

if !demo {
    print(`MQTT broker listening on ${b.tcp} — Ctrl+C to stop`)
    Fogu.signal.wait()             // serve until Ctrl+C / SIGTERM
    b.close()
    Fogu.exit(0)
}
print("demo broker started on a free port")

// --demo: a regular MQTT client (fogu:mqtt over TCP) talks to the broker
const client = mqtt.connect(b.url, { clientId: "demo-client" })?
client.subscribe("demo/#", { qos: 1 })?
// fogu:mqtt's subscribe() returns before the broker has processed it: wait for it
while b.stats().subscriptions == 0 {
    Fogu.sleep(5ms)
}
client.publish("demo/hello", "world", { qos: 1 })?
client.publish("demo/count", "42")?
for i in 0..2 {
    const m = client.next(2s)
    print("received:", m.topic, m.data, "qos", m.qos)
}
print("clients:", b.clients().map((c) => `${c.clientId} (${c.transport}, MQTT v${c.version})`))
const s = b.stats()
print("stats: in", s.messagesIn, "out", s.messagesOut, "connections", s.connections)
client.close()
b.close()
print("stopped")
```

`fogu examples/01-minimal-broker.fg --demo`:

```text
demo broker started on a free port
received: demo/hello world qos 1
received: demo/count 42 qos 0
clients: [demo-client (tcp, MQTT v4)]
stats: in 2 out 2 connections 1
stopped
```

Without `--demo`, it prints `MQTT broker listening on 0.0.0.0:1883 — Ctrl+C to stop`
and serves until you stop it.

### 2. Inline publish/subscribe

The program that hosts the broker is a client too. It publishes and
subscribes straight into the broker, with no socket and no MQTT encoding.

```fogu
import mqttd from "mqtt-broker"
import time from "fogu:time"

let b = mqttd.start({ tcp: "127.0.0.1:0" })?
let app = b.inline({ clientId: "app" })   // b.publish/b.subscribe use the default "$inline"

// 1. next(timeout): wait for one message (other `fg` tasks keep running)
let sub = app.subscribe("orders/+")?
app.publish("orders/new", { id: 1, item: "coffee" })?     // maps/lists travel as JSON
const m = sub.next(1s)
print("next:", m.topic, m.payload, "→ item", m.json().item, "from", m.clientId)

// 2. on(filter, fn): a callback in an `fg` task
const seen = []
app.on("alerts/#", fn(msg) { seen.push(`${msg.topic}=${msg.payload}`) })
b.publish("alerts/disk", "92%")?
b.publish("alerts/cpu", "high")?
time.delay(50ms)
print("on:", seen)

// 3. channel(): iterate with `for … in`
const done = chan()
let ticks = app.subscribe("ticks")?
fg fn() {
    for msg in ticks.channel() {
        print("channel:", msg.payload)
        if msg.payload == "3" {
            break
        }
    }
    done <- true
}()
for i in 1..4 {
    b.publish("ticks", str(i))?
}
<-done
ticks.close()

// 4. drain(): whatever is queued now, without waiting
let batch = app.subscribe("metrics/#")?
const items = []
for i in 0..5 {
    items.push([`metrics/m${i}`, str(i * 10)])
}
print("publishMany delivered:", app.publishMany(items)?)
print("drain:", batch.drain().map((x) => x.payload))

print("deliveries to nobody:", b.publish("nobody/listens", "x")?)
print("topic match:", mqttd.matches("sensors/+/temp", "sensors/k1/temp"), mqttd.matches("sensors/#", "other/x"))
b.close()
const [_x, err] = sub.next(10ms)
print("after close:", err.message)
```

Output:

```text
next: orders/new {"id":1,"item":"coffee"} → item coffee from app
on: [alerts/disk=92%, alerts/cpu=high]
channel: 1
channel: 2
channel: 3
publishMany delivered: 5
drain: [0, 10, 20, 30, 40]
deliveries to nobody: 0
topic match: true false
after close: subscription closed
```

### 3. Users, passwords and ACLs

Use `users` to require a login and `acl` to control which topics each user
may publish to and subscribe to. In ACL filters, `%u` stands for the user
name and `%c` for the client id.

```fogu
import mqttd from "mqtt-broker"
import mqtt from "fogu:mqtt"

let b = mqttd.start({
    tcp: "127.0.0.1:0",
    users: { device: "dev-pass", dashboard: "dash-pass", admin: "admin-pass" },
    acl: {
        device: { publish: ["devices/%c/#"], subscribe: ["cmd/%c/#"] },
        dashboard: { publish: [], subscribe: ["devices/#"] },
        admin: { publish: ["#"], subscribe: ["#"] },
    },
})?

fn reason(err) {                       // the error without the address
    const parts = err.message.split(": ")
    return parts[len(parts) - 1]
}

const [_a, e1] = mqtt.connect(b.url, { clientId: "anon", timeout: 2s })
print("anonymous:     ", reason(e1))
const [_w, e2] = mqtt.connect(b.url, { clientId: "x", username: "device", password: "wrong", timeout: 2s })
print("wrong password:", reason(e2))
print("rejected so far:", b.stats().rejected)

const sensor = mqtt.connect(b.url, { clientId: "sensor-7", username: "device", password: "dev-pass" })?
const screen = mqtt.connect(b.url, { clientId: "screen", username: "dashboard", password: "dash-pass" })?
const admin = mqtt.connect(b.url, { clientId: "ops", username: "admin", password: "admin-pass" })?

screen.subscribe("devices/#", { qos: 1 })?
screen.subscribe("cmd/#", { qos: 1 })?                // denied for "dashboard"
sensor.subscribe("cmd/sensor-7/#", { qos: 1 })?       // allowed by cmd/%c/#
while b.stats().subscriptions < 2 {
    Fogu.sleep(5ms)
}
for id in ["sensor-7", "screen", "ops"] {
    const c = b.clients().find((x) => x.clientId == id)
    print(`${c.clientId} (${c.username}) subscriptions:`, c.subscriptions)
}

sensor.publish("devices/sensor-7/temp", "21.5", { qos: 1 })?   // allowed
sensor.publish("devices/sensor-8/temp", "99", { qos: 1 })?     // another device's topic: dropped
screen.publish("devices/screen/x", "1", { qos: 1 })?           // dashboard may not publish
admin.publish("cmd/sensor-7/reboot", "now", { qos: 1 })?       // admin may do anything

const s1 = screen.next(2s)
print("screen got:", s1.topic, s1.data, "· then:", screen.next(300ms))
const s2 = sensor.next(2s)
print("sensor got:", s2.topic, s2.data)

b.publish("cmd/screen/refresh", "1")?     // the inline client bypasses the ACL…
print("screen gets cmd/screen/refresh?", screen.next(300ms) != nil)   // …but screen's SUBSCRIBE was denied
sensor.close()
screen.close()
admin.close()
b.close()
```

Output:

```text
anonymous:      not authorized
wrong password: bad user name or password
rejected so far: 2
sensor-7 (device) subscriptions: [cmd/sensor-7/#]
screen (dashboard) subscriptions: [devices/#]
ops (admin) subscriptions: []
screen got: devices/sensor-7/temp 21.5 · then: nil
sensor got: cmd/sensor-7/reboot now
screen gets cmd/screen/refresh? false
```

When a publish is denied, the broker drops it silently and still
acknowledges QoS 1/2, so the client does not get an error (MQTT 5 clients
get reason code 0x87). When a subscribe is denied, the SUBACK returns
0x80/0x87 for that filter.

### 4. Authorize and intercept hooks

Hooks are Fogu functions that make decisions at run time. `auth` checks the
logins that `users` does not cover, for example tokens from a database.
`intercept` can pass, drop or rewrite every publish from a network client.
`b.on(...)` observes events without blocking anything.

```fogu
import mqttd from "mqtt-broker"
import json from "fogu:json"
import { run } from "./_run.fg"            // runs examples/_client.fg in another process

const TOKENS = { "tok-kitchen": "kitchen", "tok-garage": "garage" }

let b = mqttd.start({
    tcp: "127.0.0.1:0",
    users: { admin: "admin-pass" },          // `users` are checked first, without the hook
    auth: fn(e) {                            // e: { clientId, username, password, address }
        const ok = e.username == "token" && TOKENS[e.password] != nil
        print(`  [auth] ${e.clientId} with ${e.password}: ${ok}`)
        return ok
    },
    // true/nil = pass, false = drop, { topic?, payload? } = rewrite
    intercept: fn(m) {
        if m.topic.starts_with("debug/") {
            print(`  [intercept] drop ${m.topic}`)
            return false
        }
        if m.topic.starts_with("raw/") {
            const topic = "sensors/" + m.topic.slice(4, len(m.topic))
            print(`  [intercept] rewrite ${m.topic} → ${topic}`)
            return { topic: topic, payload: json.stringify({ from: m.clientId, value: m.payload }) }
        }
        return true
    },
})?
b.on("connect", fn(e) { print(`  [event] connect ${e.clientId} user=${e.username}`) })
b.on("disconnect", fn(e) { print(`  [event] disconnect ${e.clientId} (${e.reason})`) })

let all = b.subscribe("#")?
print("bad token:")
print("  client:", run({ url: b.url, opts: { clientId: "intruder", username: "token", password: "guess" } }))
print("admin (from `users`, no auth hook call):")
print("  client:", run({ url: b.url, opts: { clientId: "ops", username: "admin", password: "admin-pass" } }))
print("kitchen device publishes three messages:")
print("  client:", run({
    url: b.url,
    opts: { clientId: "kitchen-1", username: "token", password: "tok-kitchen" },
    publish: [["debug/trace", "x", 1], ["raw/kitchen/temp", "21.5", 1], ["status/kitchen-1", "ok", 1]],
}))
print("routed to subscribers:")
for m in all.drain() {
    print(" ", m.topic, m.payload)
}
b.close()
```

Output:

```text
bad token:
  [auth] intruder with guess: false
  client: [connect refused: bad user name or password]
admin (from `users`, no auth hook call):
  [event] connect ops user=admin
  [event] disconnect ops (client disconnected)
  client: [connected as ops]
kitchen device publishes three messages:
  [auth] kitchen-1 with tok-kitchen: true
  [event] connect kitchen-1 user=token
  [intercept] drop debug/trace
  [intercept] rewrite raw/kitchen/temp → sensors/kitchen/temp
  [event] disconnect kitchen-1 (client disconnected)
  client: [connected as kitchen-1]
routed to subscribers:
  sensors/kitchen/temp {"from":"kitchen-1","value":"21.5"}
  status/kitchen-1 ok
```

> **Why the clients run in another process:** hooks run in this program's
> `fg` tasks. `fogu:mqtt`'s `connect()` does not yield to other tasks, so a
> fogu:mqtt client in the same program would wait for an `auth` answer that
> the blocked program can never give. Real devices are other processes
> anyway. Without `auth`/`intercept`, in-process fogu:mqtt clients work fine
> (examples 1, 3, 5, 7 and 8 use them).

### 5. Retained messages and last will

A retained message is the last known value of a topic, and a subscriber that
arrives later receives it straight away. A will is the message the broker
publishes for a client whose connection dies, which is the standard way to
track whether a device is online.

```fogu
import mqttd from "mqtt-broker"
import mqtt from "fogu:mqtt"

let b = mqttd.start({ tcp: "127.0.0.1:0" })?

// retained: a subscriber that arrives later still gets the last value
b.publish("config/sample-rate", "500", { retain: true })?
b.publish("config/units", "celsius", { retain: true })?
b.publish("config/units", "fahrenheit", { retain: true })?   // replaces the previous one
const late = mqtt.connect(b.url, { clientId: "late-subscriber" })?
late.subscribe("config/#", { qos: 1 })?
for i in 0..2 {
    const m = late.next(2s)
    print("late subscriber got:", m.topic, m.data, "retain:", m.retain)
}
late.close()
b.publish("config/sample-rate", "", { retain: true })?       // an empty payload clears it
print("retained now:", b.retained("config/#").map((m) => `${m.topic}=${m.payload}`))

// last will: "online" (retained) on connect, "offline" (retained will) when it dies
let presence = b.subscribe("devices/+/status")?
const dev = mqtt.connect(b.url, {
    clientId: "pump-1",
    keepAlive: 10,
    will: { topic: "devices/pump-1/status", payload: "offline", qos: 1, retain: true },
})?
dev.publish("devices/pump-1/status", "online", { qos: 1, retain: true })?
print("presence:", presence.next(2s).payload)

b.kick("pump-1")                    // simulates a lost connection
const w = presence.next(2s)
print("presence:", w.payload, "(the will, published for", w.clientId + ")")
print("retained status:", b.retained("devices/#").map((m) => `${m.topic}=${m.payload}`))
dev.close()

// a clean disconnect does NOT publish the will
const dev2 = mqtt.connect(b.url, {
    clientId: "pump-2",
    will: { topic: "devices/pump-2/status", payload: "offline", retain: true },
})?
dev2.publish("devices/pump-2/status", "online", { retain: true })?
const p2 = presence.next(2s)
print("presence:", p2.topic, p2.payload)
dev2.close()
print("after a clean DISCONNECT:", presence.next(300ms))
b.close()
```

Output:

```text
late subscriber got: config/sample-rate 500 retain: true
late subscriber got: config/units fahrenheit retain: true
retained now: [config/units=fahrenheit]
presence: online
presence: offline (the will, published for pump-1)
retained status: [devices/pump-1/status=offline]
presence: devices/pump-2/status online
after a clean DISCONNECT: nil
```

The broker publishes the will when the network fails, when the keep-alive
times out (after 1.5 × the keep-alive), when another connection takes over
the client id, or when you call `b.kick()`. It does not publish the will
after a clean DISCONNECT.

### 6. WebSocket listener for a browser page

Browsers cannot open TCP sockets, so they speak MQTT over WebSocket. Turn on
the `ws` listener, and the page
[`examples/data/dashboard.html`](examples/data/dashboard.html), which loads
MQTT.js from a CDN, connects to `ws://<host>:8083/mqtt`, shows every
`sensors/#` value live, and publishes `cmd/ping` when you click its button.

The core of the example (the full file adds the `--demo` mode):

```fogu
let b = mqttd.start({ tcp: "127.0.0.1:1883", ws: "127.0.0.1:8083" })?

const app = web.app()               // fogu:web serves the page
app.get("/", (ctx) => web.redirect(`/dashboard.html?ws=ws://${b.ws}/mqtt`))
app.static("/", Fogu.asset("examples/data"))
app.listen(8080, { quiet: true })?

b.inline().on("cmd/#", fn(m) { print("command from", m.clientId + ":", m.topic, m.payload) })
// …plus a loop publishing simulated sensors/<room>/temperature values
```

The page needs only this from MQTT.js:

```js
const client = mqtt.connect("ws://127.0.0.1:8083/mqtt");
client.on("connect", () => client.subscribe("sensors/#"));
client.on("message", (topic, payload) => { /* update the table */ });
client.publish("cmd/ping", "hello");
```

`fogu examples/06-websocket-browser.fg` serves the page. Open
`http://127.0.0.1:8080` to see it (**this part needs a browser**). The
`--demo` flag does what the browser would do, without one: it fetches the
page, then connects with `fogu:websocket` and sends hand-made MQTT packets.

```text
page: 200 true
subprotocol: mqtt
CONNACK: 20020000
SUBACK: 9003000100
PUBLISH to the browser: sensors/kitchen/temperature 21.5
command from browser-demo: cmd/ping pong
clients: [browser-demo:ws]
```

To reach the page from other machines, use `ws: "0.0.0.0:8083"` and
`app.listen("0.0.0.0:8080")`. For HTTPS pages, use `wss: { addr, cert, key }`,
because browsers block `ws://` on `https://` pages. Users and ACLs apply to
WebSocket clients too: pass `{ username, password }` to `mqtt.connect`.

### 7. Bridge MQTT to an HTTP API

This example gives a REST API to programs that cannot speak MQTT. A POST
publishes into the broker, and GET requests return the latest values. It is
built from one inline subscription and a `fogu:web` app. Here is the core of
the example; the file adds the `--demo` mode and trims `/stats`:

```fogu
let b = mqttd.start({ tcp: "0.0.0.0:1883" })?

// the latest payload of every topic, kept by an inline subscription
const last = {}
b.inline({ clientId: "http-bridge" }).on("#", fn(m) {
    last[m.topic] = { value: m.payload, from: m.clientId }
})

const app = web.app()
app.post("/publish", (ctx) => {
    const topic = ctx.query.topic ?? ""        // in the query string: it is URL-decoded
    if topic == "" || topic.contains("+") || topic.contains("#") {
        return web.json({ error: "invalid topic" }, { status: 400 })
    }
    let n = b.inline({ clientId: "http" }).publish(topic, ctx.body, { qos: 1, retain: ctx.query.retain == "1" })?
    return { topic: topic, deliveries: n }
})
app.get("/last", (ctx) => last)
app.get("/retained", (ctx) => {
    const filter = ctx.query.filter ?? "#"
    if !mqttd.validFilter(filter) {
        return web.json({ error: "invalid filter" }, { status: 400 })
    }
    return b.retained(filter).map((m) => ({ topic: m.topic, value: m.payload }))
})
app.get("/stats", (ctx) => b.stats())
app.listen(8080)?
Fogu.signal.wait()
```

```sh
curl -X POST --data 21.5 'http://127.0.0.1:8080/publish?topic=sensors/kitchen/temp&retain=1'
# {"deliveries":1,"topic":"sensors/kitchen/temp"}
curl 'http://127.0.0.1:8080/retained?filter=sensors/%23'
# [{"topic":"sensors/kitchen/temp","value":"21.5"}]
```

In `--demo` mode, an MQTT device (`thermo-1`) publishes readings and listens
on `cmd/thermo-1/#`, and the program then calls its own API:

```text
POST /publish?topic=cmd/thermo-1/setpoint → 200 {"deliveries":2,"topic":"cmd/thermo-1/setpoint"}
device got: cmd/thermo-1/setpoint 23.0
POST /publish?topic=sensors/kitchen/temp&retain=1 → 200 {"deliveries":1,"topic":"sensors/kitchen/temp"}
POST /publish?topic=bad/# → 400 {"error":"invalid topic"}
GET /last → {"cmd/thermo-1/setpoint":{"from":"http","value":"23.0"},"sensors/kitchen/temp":{"from":"http","value":"20.4"},"sensors/office/humidity":{"from":"thermo-1","value":"41"},"sensors/office/temp":{"from":"thermo-1","value":"22.1"}}
GET /retained?filter=sensors/# → [{"topic":"sensors/kitchen/temp","value":"20.4"},{"topic":"sensors/office/temp","value":"22.1"}]
GET /stats → {"clients":1,"messagesIn":4,"messagesOut":5,"retained":2}
```

The topic goes in the query string rather than the path because a path with
`%2F` or `%23` is not decoded (`ctx.path` is raw). `deliveries: 2` counts the
device and the `"#"` subscription of the bridge.

### 8. Sensor dashboard: aggregate topics

Many sensors publish to `sensors/<room>/<kind>`. One inline subscription
folds their readings into count, min, max and average per topic, and the
program publishes a **retained** JSON summary on `dashboard/summary`, so any
screen, including one that connects later, gets the current state at once.
Here is the core of the example; the file adds `record()`, `summary()` and the
table printing:

```fogu
let readings = b.inline({ clientId: "aggregator" }).subscribe("sensors/+/+")?

const screen = mqtt.connect(b.url, { clientId: "screen" })?   // any MQTT client
screen.subscribe("dashboard/summary", { qos: 1 })?

for round in 0..4 {
    // …three simulated sensors publish temperature and humidity…
    for m in readings.drain() {          // fold what arrived since the last round
        record(m)                        // updates stats[room.kind]: count, min, max, sum, last
    }
    b.publish("dashboard/summary", summary(), { qos: 1, retain: true })?   // a map → JSON
    time.delay(20ms)
}
```

Output (the screen prints the last summary it received):

```text
summaries received by the screen: 4 · the last one:
sensor                n   last    min    max    avg
garage.humidity       4   53.0   50.0   53.0   51.5
garage.temperature    4   23.0   22.0   23.5   22.8
kitchen.humidity      4   43.0   40.0   43.0   41.5
kitchen.temperature   4   18.5   18.0   20.0   18.9
office.humidity       4   48.0   45.0   48.0   46.5
office.temperature    4   22.0   20.0   22.0   21.1
retained summary size: 438 bytes
```

In a real dashboard, put the fold-and-publish step in a `loop { …; time.delay(1s) }`.
Show it in the browser with example 6, or over HTTP with example 7.

### 9. Everything together: a sensor simulator

This example (formerly `examples/broker.fg`) runs a broker on
`127.0.0.1:1883` and `ws://127.0.0.1:8083/mqtt` with user `dev` / `secret`,
an ACL, logging hooks for connect, disconnect and subscribe, three simulated
sensors that obey `cmd/interval <ms>`, and stats every 5 seconds.

```sh
fogu examples/09-sensor-simulator.fg          # serve until Ctrl+C
fogu examples/09-sensor-simulator.fg 10       # stop after 10 seconds
mosquitto_sub -p 1883 -u dev -P secret -t 'sensors/#' -v
mosquitto_pub -p 1883 -u dev -P secret -t cmd/interval -m 500
```

`--demo` runs a client process (user `dev`) that subscribes to
`sensors/kitchen/#`, sets the interval to 200 ms and reads two values:

```text
2026-10-29T12:30:54.394Z INFO  MQTT broker on mqtt://127.0.0.1:1883 and ws://127.0.0.1:8083/mqtt (user dev / secret)
2026-10-29T12:30:54.790Z INFO  + console (dev, tcp, MQTT v4) from 127.0.0.1:49400
2026-10-29T12:30:54.825Z INFO  command cmd/interval = 200 (from console)
2026-10-29T12:30:54.828Z INFO    console subscribed [sensors/kitchen/#]
2026-10-29T12:30:55.717Z INFO  - console: client disconnected (will sent: false)
2026-10-29T12:30:55.844Z INFO  client: connected as console
2026-10-29T12:30:55.844Z INFO  client: got sensors/kitchen/temperature 20.0
2026-10-29T12:30:55.844Z INFO  client: got sensors/kitchen/temperature 20.7
2026-10-29T12:30:59.405Z INFO  clients 0 · subscriptions 1 · retained 4 · in 65 · out 4
{bytesIn: 47, bytesOut: 118, clients: 0, connections: 1, dropped: 0, eventsDropped: 0, inlineSubscriptions: 1, messagesIn: 93, messagesOut: 4, queued: 0, rejected: 0, retained: 4, sessions: 0, subscriptions: 1, uptime: 6.652023282}
```

The first value, `20.0`, is the retained reading the client gets as soon as
it subscribes. The timestamps, the address and the counters vary from run to
run.

### 10. Throughput tips

Every inline call is one request to the native core. Batch when the volume
is high:

```fogu
let b = mqttd.start({ tcp: "127.0.0.1:0", queue: n + 100 })?  // queue: what a subscription keeps
c.publishMany(batch)?            // [[topic, payload], …]: one native call for many messages
const items = sub.drain(1000)    // what is queued now, without waiting
print(sub.dropped())             // > 0 means the queue overflowed: read faster or raise `queue`
```

`fogu examples/10-throughput.fg`, measured on an AMD Ryzen 7 5700U (8 cores
/ 16 threads, WSL2, Linux 5.15). The machine was **busy** during the run (load
average about 25 from other jobs), so read these as lower bounds and as
ratios, not as capacity:

```text
publish() loop:        22161 msg/s
next() one by one:     30580 msg/s (50000 received)
publishMany() x1000:   75907 msg/s
drain(1000) batches:   27606 msg/s (50000 received)
dropped: 0 · queued now: 0
```

`tests/bench.fg 100000` on the same busy machine, which also measures TCP
clients (fogu:mqtt, QoS 0, 18-byte payloads):

```text
inline publish:            13461 msg/s
inline publishMany:        40877 msg/s
TCP → inline:              14646 msg/s
inline → TCP:              7899 msg/s
```

These numbers mostly measure the Fogu side, meaning one JSON request per
call and one `Message` struct per received message. The broker core runs on
its own tokio threads. `cargo test --release -- --ignored --nocapture throughput`
in `native/` measures the core with no Fogu in the loop.

- Use `publishMany` for bursts. It was about 3× faster than a `publish()` loop here.
- Reading speed is about the same with `next()` and `drain()`. Use `drain()`
  to process what has arrived on a timer, as example 8 does, and `next()` or
  `each()` to react to each message.
- Size `queue` for your bursts. When an inline subscription's queue is full,
  the broker drops the **oldest** messages, and `sub.dropped()` counts them.
- Prefer QoS 0 for high-rate telemetry. QoS 1/2 add acknowledgements per
  message on network clients.
- Keep hook functions (`auth`, `intercept`) fast. An `intercept` handler holds
  back that client's next packets until it answers.

## The broker

- MQTT 3.1, 3.1.1 and 5.0; CONNECT with user/password; PUBLISH QoS 0, 1, 2
  (both directions, QoS 2 exactly once); SUBSCRIBE / UNSUBSCRIBE with `+` and
  `#` (`$`-topics are not matched by a leading wildcard); retained messages
  (an empty retained payload clears); will messages (on a network failure,
  keep-alive timeout, takeover or `kick`, not after a clean DISCONNECT);
  clean and persistent sessions in memory (offline QoS 1/2 queue, MQTT 5
  session expiry); keep-alive (1.5 ×); session takeover.
- MQTT 5: properties carried end to end (content type, response topic,
  correlation data, message expiry, user properties), subscription
  identifiers, no-local, retain-as-published, retain handling, topic aliases
  from clients, **shared subscriptions** (`$share/group/filter`, round robin),
  receive maximum, maximum packet size, reason codes, server DISCONNECT with a
  reason, assigned client ids.
- Listeners: `tcp`, `tls` (cert + key PEM), `ws` and `wss` (any path, answers
  the `mqtt` subprotocol, so browsers with MQTT.js work at `ws://host:port/mqtt`).
- Tested against Eclipse Paho (Python; TCP 3.1.1 and 5, WebSocket, TLS) and
  mosquitto_pub / mosquitto_sub (`tests/interop.fg`).

## API reference

```fogu
import mqttd from "mqtt-broker"
```

### `mqttd.start(opts)` → Broker · error

| option | default | |
| --- | --- | --- |
| `tcp` | `"127.0.0.1:1883"` | `"host:port"`, a port number (on 127.0.0.1), `":port"` (all interfaces) or `false`. Port 0 picks a free one. |
| `ws` | off | like `tcp` |
| `tls`, `wss` | off | `{ addr, cert, key }` (PEM files) |
| `users` | none | `{ name: password }` |
| `allowAnonymous` | `true` without `users` and `auth` | |
| `acl` | everything allowed | `{ user \| "*" \| "anonymous": { publish: [filters], subscribe: [filters] } }`; `%u` / `%c` = user name / client id. With an `acl`, a user without a rule (and no `"*"`) may do nothing. |
| `auth` | | `fn(e) → bool`, same as `b.authorize` |
| `intercept` | | `fn(msg)`, same as `b.intercept` |
| `queue` | 10000 | messages kept per inline subscription (when full, the oldest are dropped) |
| `maxQueued` | 1000 | QoS 1/2 messages kept per offline persistent session |
| `maxPacketSize` | 4 MiB | |
| `maxClients` | 10000 | |
| `maxKeepAlive` | 0 (the client's) | |
| `hookTimeout` | 5s | how long `auth` / `intercept` may take (then: refuse / pass) |

### Broker

Fields: `tcp`, `tls`, `ws`, `wss` (the bound `"host:port"`, or nil), `port`
(TCP port) and `url` (`mqtt://…`, with `127.0.0.1` for `0.0.0.0`).

| method | |
| --- | --- |
| `b.inline({ clientId })` → InlineClient | named inline client; `b.inline()` is the default `"$inline"` |
| `b.publish(...)`, `b.subscribe(...)` | shorthands for `b.inline().publish/subscribe` |
| `b.on(event, fn(e))` | `connect` `disconnect` `publish` `subscribe` `unsubscribe` or `*`; observe-only, network clients only |
| `b.authorize(fn(e) → bool)` | `e: { clientId, username, password, address }`; `users` are checked first |
| `b.intercept(fn(msg))` | `msg: { clientId, username, topic, payload, qos, retain }`; return `true`/nil (pass), `false` (drop), `{ topic?, payload? }` (rewrite) |
| `b.stats()` | `{ clients, sessions, subscriptions, inlineSubscriptions, retained, queued, messagesIn, messagesOut, bytesIn, bytesOut, dropped, connections, rejected, eventsDropped, uptime }`. `subscriptions` includes the inline ones. |
| `b.clients()` | `[{ clientId, username, address, transport, version, connected, subscriptions, queued, since }]` (absent persistent sessions too) |
| `b.kick(clientId)` → bool | disconnects a client (its will is published) |
| `b.retained(filter = "#")` → [Message] | |
| `b.isClosed()` | |
| `b.close()` | stops the listeners, disconnects the clients (MQTT 5: "server shutting down") and ends the inline subscriptions; the ports are free when it returns |

### InlineClient

The inline client bypasses authentication, the ACL and `intercept`, because
it is the program itself.

| method | |
| --- | --- |
| `c.publish(topic, payload, opts?)` → int · error | deliveries. `payload`: str, buffer, or any value (sent as JSON). `opts: { qos, retain, contentType, responseTopic, correlationData, messageExpiry, userProperties }` |
| `c.publishMany([[topic, payload], …], { qos, retain })` → int · error | one native call for many messages |
| `c.subscribe(filter \| [filters], { qos = 2, queue, retainHandling, retainAsPublished })` → Subscription · error | retained messages arrive first |
| `c.on(filter, fn(msg))` → Subscription | `subscribe` + `each` |
| `c.retained(filter = "#")` → [Message] | |

### Subscription

| method | |
| --- | --- |
| `sub.next(timeout?)` → Message · nil · error | nil on timeout, error once closed; waits cooperatively |
| `sub.tryNext()` → Message · nil · error | no waiting |
| `sub.drain(max = 1000)` → [Message] | what is queued now |
| `sub.each(fn(msg))` | in an `fg` task, until the subscription or broker closes |
| `sub.channel(size = 256)` → chan | `for msg in sub.channel() { … }` (a struct is not iterable, a channel is) |
| `sub.queued()`, `sub.dropped()`, `sub.isClosed()` | |
| `sub.close()` / `sub.unsubscribe()` | |

### Message

`topic`, `payload` (a str when the bytes are UTF-8, else the buffer), `bytes`
(always a buffer), `data` (= payload, the name fogu:mqtt uses), `qos`,
`retain`, `clientId` (the publisher), `props` (MQTT 5 properties or nil),
`text()`, `json()` and `matches(filter)`.

### Module functions

| | |
| --- | --- |
| `mqttd.matches(filter, topic)` → bool | MQTT topic matching |
| `mqttd.validFilter(filter)` → bool | |
| `mqttd.version`, `mqttd.nativeVersion()` | |
| `mqttd.load()`, `mqttd.libraryPath()`, `mqttd.setLibrary(path)` | the native library |
| `mqttd.handles()` | live native objects (brokers + subscriptions) |

## Troubleshooting / FAQ

**`cannot listen on 127.0.0.1:1883 (tcp): Address already in use`.** Another
broker, often a system Mosquitto, or an earlier run is using the port. Pick
another port, or use `tcp: "127.0.0.1:0"` and read `b.port`. On Linux,
`ss -ltnp | grep 1883` shows the owner. After `b.close()` the port is free
at once, so a restart in the same program works.

**A client cannot connect (`Connection refused`).** Check the address. The
default `tcp` is `127.0.0.1:1883`, which accepts only the same machine. Use
`"0.0.0.0:1883"` (or `":1883"`) for other machines and containers, and open
the firewall. Browsers need the `ws` (or `wss`) listener and the URL
`ws://host:port/mqtt`, not the TCP port.

**`not authorized` or `bad user name or password`.** As soon as `users` or
`auth` is set, anonymous clients are refused (`allowAnonymous: true` lets
them in). A user in `users` is checked against its password, and the `auth`
hook is only asked about the others. `b.stats().rejected` counts refusals.

**A client publishes but nobody receives anything.** If the ACL denies a
publish, the broker drops it silently, and QoS 1/2 is still acknowledged.
Check the user's `publish` filters, and remember that `%c` is the **client
id**, not the user name. A user with no rule and no `"*"` rule may do nothing.

**A subscription gets no messages.** The ACL may have denied the filter:
`b.clients()` lists only the subscriptions that were granted. Also, fogu:mqtt's
`subscribe()` returns before the broker has processed it, so wait until the
filter appears in `b.clients()[i].subscriptions` before publishing.

**My program hangs when a fogu:mqtt client connects to its own broker.** Hooks
(`auth`, `intercept`) are answered by this program's tasks, and fogu:mqtt's
`connect` does not yield. Run that client in another process (see example 4)
or drop the hook. If the hook does not answer within `hookTimeout` (5s), the
login is refused and the intercepted message passes.

**Messages are missing from an inline subscription.** The queue was full
(`sub.dropped() > 0`). Read faster (`drain`), or raise `queue`.

**`the native library libfogu_mqttd.so was not found`.** `fogu add mqtt-broker` installs prebuilt
binaries for Linux x64 and Windows x64. On other platforms, build it (see
[Build](#build)) or point `$FOGU_MQTT_BROKER_LIB` at the `.so` / `.dll`.

## Limitations

- Not supported: enhanced authentication (AUTH packets), will delay interval
  (wills go out at once), `$SYS` topics (use `b.stats()`), persistence to
  disk (sessions and retained messages live in memory), clustering and bridging
  to other brokers.
- The inline client bypasses auth, the ACL and `intercept`.
- `b.on(...)` events are observe-only, and they only cover network clients.
- Hooks run on the Fogu thread. A hook that does slow, non-yielding work
  delays logins and publishes (up to `hookTimeout`).
- Prebuilt native binaries: Linux x64 and Windows x64.

## How it works

The library has two halves:

- **Fogu code** (`main.fg`, `_objects.fg`, `_native.fg`): the module and the
  structs `Broker`, `InlineClient`, `Subscription` and `Message`.
- **A native Rust core** (`native/`, a `cdylib`): a compact broker written
  for this library on **tokio** (its own runtime with 2 worker threads),
  `tokio-tungstenite` (WebSocket) and `tokio-rustls` with *ring* (TLS). Fogu
  reaches it **only through `fogu:ffi`**, with a three-function JSON C ABI
  (`native/include/fogu_mqttd.h`).

`fogu:ffi` has no callbacks, and Fogu code runs on one thread with
cooperative `fg` tasks. So the broker runs entirely on the library's own
threads, and every native call returns at once:

- Each inline subscription is a native **queue**. `next()` drains it in
  batches of up to 1000, and while the queue is empty it sleeps with
  `time.delay` (1 → 5 ms back-off), so other tasks keep running.
- Hook events go to one native **event queue**. The first `b.on`,
  `authorize` or `intercept` starts one pump `fg` task that drains the queue
  and calls the Fogu functions. Events are only produced for the kinds that
  have a handler.
- `authorize` and `intercept` are **questions**. The connection's tokio task
  awaits the answer without blocking any thread, so only that client waits.

### Why a compact broker of its own, not rumqttd

rumqttd was the first candidate, because it has `Broker::link` for local
clients. However, it cannot be **stopped** in-process (its `start()` owns
blocking threads with no shutdown), its MQTT 5 support is partial, and it has
no hooks for connect, subscribe or publish decisions. This core is about 2500
lines of Rust, plus tests. It closes cleanly (the ports are free when
`close()` returns), and the hooks sit exactly where they are needed. The
cdylib is about 2.8 MB on Linux and 5 MB on Windows.

## Build

```sh
cd libs/mqtt-broker/native
cargo build --release                                  # target/release/libfogu_mqttd.so
cargo build --release --target x86_64-pc-windows-gnu   # fogu_mqttd.dll (mingw; no cmake/NASM: ring)
```

The library is looked for in: `setLibrary(path)`, `$FOGU_MQTT_BROKER_LIB`
(file or folder), `native/target/release/` and `native/lib/` of the project
(`.`, `libs/mqtt-broker`, `fogu_modules/mqtt-broker`), `$FOGU_LIBS/mqtt-broker`,
`$FOGU_HOME/libs/mqtt-broker` and `$FOGU_HOME/fogu_modules/mqtt-broker@*/`
(where `fogu add mqtt-broker` puts the prebuilt Linux/Windows binaries).

## Tests

```sh
cd libs/mqtt-broker
fogu tests/run.fg                 # output tests + third-party interop
fogu tests/bench.fg 100000        # throughput
cd native && cargo test --release # codec, routing, ACL, C ABI over a raw socket
cargo test --release -- --ignored --nocapture throughput   # broker capacity, no Fogu in the loop
```

- `routing.fg`: inline → TCP (fogu:mqtt) and TCP → inline, `+`/`#`/`$SYS`,
  multi-filter subscriptions, retained (set, read, clear), binary and JSON
  payloads, QoS 1 and 2, MQTT 5 properties both ways, no-local.
- `auth.fg`: users, anonymous/wrong password/unknown user refused, ACL with
  `%c`, the `authorize` and `intercept` hooks.
- `session.fg`: wills (abnormal exit, kick, keep-alive timeout of a raw
  `fogu:net` client), no will after DISCONNECT, persistent sessions with
  offline QoS 1 queue, clean sessions, takeover.
- `lifecycle.fg`: hook events, a WebSocket client (`fogu:websocket`, raw MQTT
  frames), stats, close (port free, subscriptions closed, errors after
  close), restart on the same port, handle counts.
- `interop.fg`: **Eclipse Paho (Python)** over TCP 3.1.1, TCP 5, WebSocket and
  TLS (self-signed certificate from openssl), and **mosquitto_pub /
  mosquitto_sub**; each is skipped when not installed (`PYTHONPATH`, `PATH`).

## License

MIT — Edmilson Soares.
