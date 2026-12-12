# supervisor

Restarts workers when they end. **Experimental** (Fogu 0.8.11+): it exists so that
programs can show what supervision must do before the runtime is asked to do any of it.
The design, its limits and its measurements are in the language's
`docs/architecture/fde-supervision.md`.

```fogu
import supervisor from "supervisor"
import sync from "fogu:sync"

const sup = supervisor.start([
    { name: "store", start: fn() { return sync.Worker("./store.fg") } },
    { name: "api", start: fn() { return sync.Worker("./api.fg") }, restart: "transient" },
], { strategy: "restForOne", intensity: 3, period: 5s })?

let w = sup.worker("store")
const [v, err] = w.call("get", "k")
if err != nil {
    w = sup.restarted("store", w)      // waits for the replacement (nil if none comes)
}

const end = <-sup.done                 // { reason: "closed" | "failed", message, code }
```

## Children

A child is a map:

| key | |
|---|---|
| `name` | unique text |
| `start` | a function returning the child, a child and an error, or an error |
| `restart` | `"permanent"` (default): restarted after any end but a close by someone else · `"transient"`: only after a failure or an exit with a code other than 0 · `"temporary"`: never |

What `start` returns is any value with a `done` channel that yields
`{ reason, message, code }` once and a `close()` method: a `sync.Worker`, or another
`Supervisor` (trees).

## Options

| option | default | |
|---|---|---|
| `strategy` | `"oneForOne"` | `"oneForOne"`: restart the child that ended · `"oneForAll"`: close the others (in reverse order) and start them all again · `"restForOne"`: the same for the children after it in the list |
| `intensity`, `period` | `3`, `5s` | more restarts than `intensity` within `period` and the supervisor gives up: it closes the children and `done` yields `{ reason: "failed" }` |
| `shutdown` | `5s` | how long to wait for a child being closed (§ below) |
| `onEvent` | | `fn(event)`, given each event: `start`, `startFailed`, `end`, `restart`, `stop`, `stuck`, `done` |

## The supervisor

- `worker(name)`: the child running now, or nil.
- `restarted(name, old, limit = 5s)`: the child that replaced `old`, waiting for it; nil if
  none comes within `limit` (not restarted, or the supervisor ended).
- `children()`: `[{ name, running, restarts }]`; `restarts()`: how many restarts it made.
- `close()`: closes the children in reverse order, then `done` yields `{ reason: "closed" }`.
- `done`: a channel, usable in `select`, as a worker's.

## What to know

- **It runs in tasks of the thread that called `start`.** A restart happens when that
  thread waits (a call, a channel, `time.delay`, `restarted`). A worker that just failed
  is still what `worker(name)` returns until then: after an error, wait with
  `restarted(name, old)`.
- **A restart is not a rollback.** The old worker's memory and tasks are freed and the
  sockets its tasks waited on are closed; whatever it did outside (a row written, a
  message published) stays. Its new instance runs its program's top level again, so
  `start` must be safe to run more than once. Calls in flight get the old worker's error
  and are not retried.
- **A `sync.Channel`** the old worker held is closed if no other thread holds it: give a
  child its channels in `start`, so a new instance gets new ones.
- **A worker cannot be ended in the middle of a call.** Closing waits for the call in
  progress; after `shutdown` the supervisor goes on (event `stuck`) and the old worker
  ends after its call, for a while beside the new one.
- Supervisors run on their creator's thread; only the children are threads.

## Tests

```sh
fogu tests/run.fg          # every test on the three engines, and the examples
fogu bench/scale.fg 100    # the measurements for 100 children
```
