"""Third-party client check: Eclipse Paho (Python) against the Fogu broker.

    python3 interop_paho.py <tcp port> <ws port> [<tls port>]

Each transport: connect, read the retained message the Fogu side published
(inline → paho), subscribe, publish QoS 0/1/2 and get them back (paho →
broker → paho; the Fogu side also sees them on an inline subscription).
Prints one "ok ..." line per check, "FAIL ..." otherwise.
"""
import ssl
import sys
import threading

import paho.mqtt.client as mqtt

tcp, ws = int(sys.argv[1]), int(sys.argv[2])
tls = int(sys.argv[3]) if len(sys.argv) > 3 else None


def run(name, port, transport="tcp", version=mqtt.MQTTv311, use_tls=False):
    got = []
    done = threading.Event()
    subscribed = threading.Event()

    def on_message(c, u, msg):
        got.append((msg.topic, msg.payload.decode(), msg.qos, bool(msg.retain)))
        if len(got) >= 4:
            done.set()

    c = mqtt.Client(mqtt.CallbackAPIVersion.VERSION2, client_id="paho-" + name, transport=transport, protocol=version)
    c.on_message = on_message
    c.on_subscribe = lambda *a: subscribed.set()
    if transport == "websockets":
        c.ws_set_options(path="/mqtt")
    if use_tls:
        c.tls_set(cert_reqs=ssl.CERT_NONE)
        c.tls_insecure_set(True)
    c.connect("127.0.0.1", port, keepalive=30)
    c.loop_start()
    c.subscribe([("interop/retained", 1), ("interop/" + name + "/#", 2)])
    if not subscribed.wait(3):
        print("FAIL", name, "no SUBACK")
        return
    for q in (0, 1, 2):
        info = c.publish("interop/%s/q%d" % (name, q), "hello q%d" % q, qos=q)
        info.wait_for_publish(3)
    done.wait(3)
    c.disconnect()
    c.loop_stop()
    retained = [g for g in got if g[0] == "interop/retained"]
    own = sorted(g for g in got if g[0] != "interop/retained")
    ok = retained == [("interop/retained", "from fogu", 1, True)] and [g[2] for g in own] == [0, 1, 2]
    print("ok" if ok else "FAIL", name, retained[0][1] if retained else None, [g[1] for g in own])


run("tcp311", tcp)
run("tcp5", tcp, version=mqtt.MQTTv5)
run("ws", ws, transport="websockets")
if tls:
    run("tls", tls, use_tls=True)
