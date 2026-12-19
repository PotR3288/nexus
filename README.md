# nexus

Shared host infrastructure for [xtminer](https://github.com/PotR3288/xtminer)
and [edgecase](https://github/PotR3288/edgecase).

**License: BSD-3-Clause.** This crate contains only host-infrastructure code. It deliberately contains no PoW
algorithm logic, no config schemas, and no mining loops.

## What lives here

| module | contents |
|---|---|
| `config_util` | `ConfigLoad` tri-state loading, TOML/JSON deep-merge with mask-token semantics, RFC 7386 null-deletion handling, atomic validate-then-write config writes, `mask_secrets` |
| `api` | xmrig-compatible HTTP API server skeleton (thread-per-connection hand-rolled responder), auth, routing, `/json_rpc` control (pause/resume/stop/restart), `/log` tail parameterized by the [`ApiHooks`] trait so each miner renders its own summary/backends |
| `centcom` | CentCom managed-config client: `Client`, `ManagedConfig`, endpoint parsing, typed errors |
| `donation` | donation engine: `resolve`, `DonationStrategy::Cycle`, weighted addresses, `describe_percent`, developer/community constants |
| `logging` | `stderr_colored` (enables Windows VT on first colored line), console/file line helpers, file-only logging init, canonical miner-log path |
| `notify` | notification `Dispatcher` (sync + blocking send), `Channel` trait (no built-in carrier — fleet email lives in CentCom), `EventLog`, rate-limited events |
| `onboard` | pre-flight check framework: `Check`, `Report`, `Status`, wizard prompts (`ask_with`/`ask_required`) |
| `spinner` | console spinner start/stop |
| `stratum` | stratum protocol vocabulary: framing constants, `login_string`, `target_to_difficulty` (the sync transport was removed; the async session core is [`stratum_async`]) |
| `stratum_async` | tokio-gated async stratum session core: bounded connect/handshake with leftover re-injection, capped reads and bounded writes, event routing via the [`StratumDialect`] seam |
| `watch` | mtime config hot-reload watcher (`spawn_watcher`) + `SharedConfig` arc-swap cell, `ReloadHooks`, `LoadError`, `diff_line` |
| `work_source` | pool failover state machine: `PoolManager`, `WorkSourceEntry` trait, monotonic cooldowns, pool-selection watcher |
