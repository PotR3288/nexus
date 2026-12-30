// Copyright (c) 2026 PotR3288
// SPDX-License-Identifier: BSD-3-Clause
//! Shared host infrastructure for xtminer and edgecase.
//!
//! Everything in this crate is host plumbing both miners need identically:
//! config file machinery, the xmrig-compatible HTTP status API core, the
//! watcher, the notification dispatcher, work-source failover, stratum
//! framing, payout-address checks, and curated console output (colored lines
//! plus the pre-data spinner). Miner-specific logic (config schemas, PoW
//! algorithms, solver dispatch, mining loops) stays in the miner repos; here
//! it is expressed as small traits the miners implement.

pub mod api;
pub mod centcom;
pub mod config_util;
pub mod donation;
pub mod logging;
pub mod notify;
pub mod onboard;
pub mod spinner;
pub mod stratum;
#[cfg(feature = "tokio")]
pub mod stratum_async;
pub mod wallet;
pub mod watch;
pub mod work_source;
