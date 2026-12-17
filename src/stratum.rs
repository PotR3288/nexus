// Copyright (c) 2026 PotR3288
// SPDX-License-Identifier: BSD-3-Clause
//! Shared stratum vocabulary for the fleet's miners.
//!
//! Both miners speak the Monero pool protocol (the dialect unmodified xmrig
//! speaks — pools like Kryptex's `xtm-rx-*` / C29 `xtm-*` servers). The
//! session machinery itself (transport, reader loop, keepalives, submit
//! correlation) lives in the async core `crate::stratum_async`; protocol-
//! specific constants and helpers live with the miner that owns them — e.g.
//! xtminer's Monero framing constants and xmrig's `target`→difficulty
//! mapping moved to `xtminer::stratum` on 2026-12-17, since edgecase (C29)
//! needs none of them. What remains here is the single rule every consumer
//! shares: the login-string format.
//!
//! Protocol summary (verified live against xtm-rx-us.kryptex.network:7038):
//!
//! - `login`  `{login, pass, agent}` → `{id, job, status}` — `id` is a
//!   session handle echoed in every later request.
//! - `job`    (server push, no id) — replaces the active job.
//! - `submit` `{id, job_id, nonce, result}` → `{status: "OK"}` or an error.
//! - `keepalive` `{id}` — send periodically; pools drop silent miners.

/// Build the stratum login string: `WALLET[SEPARATOR]WORKER`. An empty
/// worker id sends the bare wallet — some pools (e.g. snipanet) parse the
/// whole field as an address and reject any suffix, even a trailing
/// separator.
pub fn login_string(wallet: &str, worker_id: &str, separator: &str) -> String {
    if worker_id.is_empty() {
        wallet.to_string()
    } else {
        format!("{wallet}{separator}{worker_id}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_string_uses_separator_and_bare_wallet_for_empty_worker() {
        assert_eq!(login_string("W", "rig1", "/"), "W/rig1");
        assert_eq!(login_string("W", "rig1", "."), "W.rig1");
        // Pools that parse the whole field as an address (snipanet) reject
        // any suffix — even a trailing separator.
        assert_eq!(login_string("W", "", "/"), "W");
    }
}
