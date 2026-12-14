# yRedis

Native Windows desktop client for managing, monitoring and diagnosing Redis,
built with Rust + egui/eframe. Implements the product specification in
[yredis-spec.md](yredis-spec.md).

```
cargo run --release
```

## Architecture

The spec describes a web UI over a management API with per-host agents. This
build collapses that into a single desktop process, because a Rust GUI removes
the need for an HTTP tier:

```
        egui UI thread (renders, never blocks)
                 |
   Arc<Mutex<ServerState>> snapshots + command channels
                 |
   +-------------+----------------+
   |             |                |
 worker A     worker B        host agent
   |             |                |
 Redis A      Redis B      Windows counters
```

- **One worker thread per configured server** ([src/rds/worker.rs](src/rds/worker.rs)):
  owns the Redis connection, polls `INFO all` on the configured interval, runs
  commands queued by the UI, and writes results into shared state. The UI never
  issues a Redis call on the render thread.
- **Host agent** ([src/host.rs](src/host.rs)): samples CPU, RAM, disks and
  network with `sysinfo`; process handles/threads, service state and the Windows
  Event Log come from short PowerShell probes at a slower cadence. Host metrics
  are only tied to the Redis process when the endpoint is local.
- **Policy gate** ([src/rds/mod.rs](src/rds/mod.rs)): every write command passes
  a read-only check and an RBAC role check before reaching the worker. Refusals
  are logged to the audit trail like any other action.

| Module | Purpose |
| --- | --- |
| [src/rds/](src/rds/) | Connection, polling, key/analysis commands, parsers |
| [src/advisor.rs](src/advisor.rs) | "Why is Redis slow?" rules and evidence |
| [src/metrics.rs](src/metrics.rs) | Ring-buffer time series and counter-to-rate conversion |
| [src/audit.rs](src/audit.rs) | Append-only JSONL audit log |
| [src/ui/](src/ui/) | One module per view group |

## Implemented

MVP (spec section 25), in full:

1. Server connection manager - multiple instances, TLS, ACL user/password,
   connect/disconnect/test, DB selector, flush and shutdown behind confirmation.
2. Real-time dashboard - health verdict, metric tiles, time-series charts with
   1 min / 5 min / 1 h / 24 h / 7 d / custom ranges.
3. Key browser - `SCAN`-only paging, pattern, type, substring, size and no-TTL
   filters, sort by key/TTL/memory.
4. Key inspector - string, hash, list, set, zset, stream and RedisJSON viewers,
   paged so large values are never fetched whole; edit, rename, duplicate,
   TTL set/remove, delete, export to JSON, copy.
5. TTL management - sampled distribution, average TTL, per-prefix coverage,
   warning when most keys never expire.
6. Memory analyzer - used/peak/dataset/overhead/fragmentation, memory by prefix,
   largest keys with an inspect workflow, large-key warning.
7. Slowlog - threshold filters, worst-duration ranking, per-command frequency.
8. Client monitor - full `CLIENT LIST` detail, idle and output-buffer flags.
9. Configuration viewer - grouped, searchable, with restart-required and
   high-impact markers; optional auto-refresh (30s to 15m, per server) and
   export of every parameter to JSON or a `redis.conf`-style file with secrets
   masked; edits require Admin and a typed confirmation.
10. Audit log - every administrative action with before/after state, result and
    request id, filterable in-app.

Beyond MVP: performance advisor (spec sections 17, 24, 26), command workload
view, pub/sub monitor, stream consumer-group inspection, replication monitor,
RDB/AOF persistence monitor with manual BGSAVE/BGREWRITEAOF, and the Windows
host view.

## Not implemented yet

Alert rules and notification channels (email, Telegram, webhook, Discord,
Slack), backup/restore management, Redis Cluster and Sentinel, multi-server
comparison, anomaly detection, and destructive stream operations (trim,
acknowledge). Nothing in the current build sends data anywhere outside the
Redis connection and the local audit file.

## Design rules the code follows

- **Read-only by default.** New connections start read-only; the flag must be
  cleared per server, and the worker refuses writes regardless of role while it
  is set.
- **Destructive actions confirm.** Flush, shutdown, delete, rename, config
  changes and manual persistence operations open a modal; the highest-risk ones
  require typing an exact phrase.
- **No blocking key enumeration.** `SCAN`, `HSCAN` and `SSCAN` everywhere;
  `KEYS` is never issued. Analyzers scan in batches with a pause between them
  and can be cancelled mid-run.
- **`MONITOR` is never used.** Command rates come from `INFO commandstats`
  deltas.
- **Sampling is labelled.** Partial scans say so and show the extrapolation
  factor rather than presenting a sample as a total.
- **Recommendations stay recommendations.** The advisor states the measurement
  behind each verdict and never changes config or keys on its own.
- **Credentials stay out of files and logs.** Passwords live in the Windows
  Credential Manager (`keyring`); config.json holds none. Error strings are
  redacted before display, and password-like config values are masked.

## Servers that block administrative commands

Managed Redis (ElastiCache, Azure Cache, Upstash) and hosts using
`rename-command` frequently remove `CONFIG`, `SLOWLOG`, `CLIENT` or `MEMORY`.
The worker detects the refusal (`unknown command`, `NOPERM`, `not allowed`),
records it once, stops retrying it for that connection, and the affected view
explains what is missing instead of showing an empty table. Reconnecting
re-tests every command. Where `CONFIG GET databases` is blocked, the database
list falls back to what `INFO Keyspace` reports rather than assuming 16.

## Storage

| Path | Contents |
| --- | --- |
| `%APPDATA%\yRedis\config.json` | Servers, role, UI preferences (no secrets) |
| `%APPDATA%\yRedis\audit.jsonl` | Audit records, append-only |
| `%APPDATA%\yRedis\exports\` | Key exports from the inspector, config exports from the Config tab |
| Windows Credential Manager | Redis passwords, keyed by server id |

## Roles

Local guard rail, recorded in the audit log: Viewer (read), Operator (+TTL
changes), Admin (+delete, config, persistence, flush, shutdown), Super Admin
(+server connection management). A fresh install starts at Super Admin so the
first connection can be added; lower it in Settings to hold yourself to
read-only or operator-level access. Note that the role is self-imposed and
changeable from the same machine - it constrains mistakes, not an attacker.

## Tests

`cargo test` covers the `INFO`/`CLIENT LIST` parsers, prefix bucketing and the
formatting helpers. Redis-facing paths need a live server and are not covered.

## Building on GitLab

[.gitlab-ci.yml](.gitlab-ci.yml) runs on `git.osdec.gov.my/tsuyu/yredis`. The
runner is Linux, so the Windows target is cross-compiled with `cargo-xwin`;
the tests instead run on Linux, since a Windows test binary cannot execute
there.

| Job | When | What it does |
| --- | --- | --- |
| `lint` | every push | `cargo xwin clippy --all-targets -D warnings` for `x86_64-pc-windows-msvc` |
| `test` | every push | `cargo test --locked` on Linux |
| `build:windows` | manual on the default branch, automatic on a `v*` tag | release build; artifact is `yRedis.exe` plus its `.sha256` |

`cargo fmt --check` is not part of the pipeline yet: the tree is not formatted,
so run `cargo fmt --all` first and the check can be added to `lint`. The exe
links the C runtime statically ([.cargo/config.toml](.cargo/config.toml)), so it
runs on a Windows machine with no Visual C++ redistributable.
