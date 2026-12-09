# xmrig Reference Inventory — nexus

**Date:** 2026-11-23 (regenerated from current HEAD) · **Method:** case-insensitive grep for `xmrig`, excluding `target/`, `.git/`, and this inventory file itself. Binary build artifacts are not counted.
**Delineation:** every reference is classified by referent — the Tari daemon's `xmrig_proxy` module (proper noun or 'xmrig proxy' phrasing) versus XMRig the miner software. No comment has been pruned or rewritten; this is a delineation only.

## Totals

| Bucket | proxy-module refs | XMRig-the-miner refs | Total |
|---|---:|---:|---:|
| code/tests | 3 | 14 | 17 |
| repo-level docs/config | 0 | 2 | 2 |
| docs/ | 2 | 2 | 4 |
| **Total** | **5** | **18** | **23** |

## Delineated listing

### code/tests


#### `src/lib.rs`

- **:6** *[XMRig-the-miner-software]* `//! config file machinery, the xmrig-compatible HTTP status API core, the`

#### `src/config_util.rs`

- **:136** *[XMRig-the-miner-software]* `// an xmrig-style `[[pool]]` chain (array of tables with `pass = "***"``

#### `src/api.rs`

- **:3** *[XMRig-the-miner-software]* `//! xmrig-compatible HTTP status API core shared by xtminer and edgecase.`
- **:9** *[XMRig-the-miner-software]* `//! This module owns that transport, the xmrig auth semantics, and the route`
- **:22** *[XMRig-the-miner-software]* `//! Auth mirrors xmrig's Httpd.cpp semantics: with a token configured, a`
- **:121** *[XMRig-the-miner-software]* `/// xmrig's auth semantics (Httpd.cpp): a configured token is required —`
- **:180** *[XMRig-the-miner-software]* `/// 4. Non-GET/PUT → 405 (before auth, matching xmrig).`
- **:373** *[XMRig-the-miner-software]* `log::info!("API listening on http://{addr} (xmrig-compatible)");`

#### `src/stratum.rs`

- **:6** *[XMRig-the-miner-software]* `//! Both miners speak the Monero pool protocol (the dialect unmodified xmrig`
- **:11** *[XMRig-the-miner-software]* `//! framing constants, the login-string rule, and xmrig's `target`→`
- **:23** *[XMRig-the-miner-software]* `//! xmrig's `target` field: the hex string is a 4-byte little-endian u32`
- **:24** *[XMRig-the-miner-software]* `//! (`target_u32`); xmrig's share target is `u64::MAX / (u32::MAX / target_u32)`,`
- **:67** *[XMRig-the-miner-software]* `/// xmrig's `setTarget` for an 8-hex-char target: the 4 bytes are read as a`
- **:68** *[XMRig-the-miner-software]* `/// little-endian u32 (`target_u32`), and xmrig's share target becomes`

#### `src/work_source.rs`

- **:42** *[xmrig_proxy (Tari daemon module — proper noun)]* `//! `node` (edgecase gRPC base node), `proxy` (xtminer's xmrig_proxy), and`
- **:56** *[xmrig_proxy (Tari daemon module — proper noun)]* `/// node) and `stratum`; xtminer uses `proxy` (xmrig_proxy) and `stratum`.`
- **:62** *[xmrig_proxy (Tari daemon module — proper noun)]* `/// Direct daemon work source, xtminer vocabulary: an xmrig_proxy HTTP`

### repo-level docs/config


#### `README.md`

- **:19** *[XMRig-the-miner-software]* `| `api` | xmrig-compatible HTTP API server skeleton (thread-per-connection hand-rolled responder), auth, routing, `/json_rpc` control (pause/resume/stop/restart), `/log` tail — parameterized by the [`ApiHooks`] trait so each miner renders its own summary/backends |`

#### `Cargo.toml`

- **:6** *[XMRig-the-miner-software]* `description = "Shared host infrastructure for xtminer and edgecase: config machinery, xmrig-compatible HTTP API core, config hot-reload watcher, notifications dispatcher, stratum framing."`

### docs/


#### `docs/code-quality-audit-prompt.md`

- **:17** *[XMRig-the-miner-software]* `the xmrig-compatible HTTP status API core, the config watcher, the notification`
- **:45** *[XMRig-the-miner-software]* `dispatch, email), `api.rs` (~725 — xmrig-compatible status API core),`
- **:106** *[xmrig_proxy (Tari daemon module — proper noun)]* `endpoint (polled by xmrig_proxy at high frequency). Identify any lock held`

#### `docs/audit-report-quality-deepseek-v4-pro.md`

- **:92** *[xmrig_proxy (Tari daemon module — proper noun)]* `- **API core** (`api.rs`): thread-per-connection, fully synchronous. No locks held across awaits (there are no awaits). Per-request allocations are the parsed `Request` struct and response JSON string — both small and short-lived. The xmrig_proxy polls at ~1 Hz.`

