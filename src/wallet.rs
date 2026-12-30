// Copyright (c) 2026 PotR3288
// SPDX-License-Identifier: BSD-3-Clause
//! Tari payout-address checks shared by xtminer and edgecase.
//!
//! A miner pays whoever owns the address in its pool login, so one wrong
//! character there keeps every share from reaching anyone. The pool's login
//! reply is still the real gate: this module only answers "does this look
//! like a Tari address, and which kind", so a pre-flight check can name the
//! specific defect instead of leaving the user to wonder why nothing arrived.
//!
//! The format comes from the `tari_common_types` crate (BSD-3-Clause). An
//! address is three base58 conversions concatenated: the network byte, the
//! features byte, then the rest. The rest holds the public keys (network,
//! features, view key, spend key for a dual address; no view key for a single
//! one), optionally a payment id, and a trailing checksum. The checksum is a
//! DammSum over the preceding bytes, not a CRC.

use std::fmt;

use crate::onboard::Check;

/// Longest payment id an address can carry, from the reference crate.
pub const MAX_PAYMENT_ID_SIZE: usize = 256;

/// Dual address with no payment id: network, features, view key, spend key,
/// checksum.
const DUAL_SIZE: usize = 67;

/// Spend-only address: network, features, spend key, checksum.
const SINGLE_SIZE: usize = 35;

const ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// DammSum reduction polynomial for a byte alphabet, from the reference
/// crate's `dammsum` module (coefficients 4, 3, 1).
const DAMM_MASK: u8 = 0x1B;

const REVERSE: [i8; 256] = build_reverse();

const fn build_reverse() -> [i8; 256] {
    let mut table = [-1i8; 256];
    let mut i = 0;
    while i < 58 {
        table[ALPHABET[i] as usize] = i as i8;
        i += 1;
    }
    table
}

/// Which Tari network an address belongs to, from its network byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    MainNet,
    StageNet,
    NextNet,
    LocalNet,
    Igor,
    Esmeralda,
    Unknown(u8),
}

impl Network {
    pub fn from_byte(byte: u8) -> Self {
        match byte {
            0x00 => Self::MainNet,
            0x01 => Self::StageNet,
            0x02 => Self::NextNet,
            0x10 => Self::LocalNet,
            0x24 => Self::Igor,
            0x26 => Self::Esmeralda,
            other => Self::Unknown(other),
        }
    }

    /// The name a config file uses for this network, the inverse of
    /// [`Network`]'s display form.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "mainnet" => Some(Self::MainNet),
            "stagenet" => Some(Self::StageNet),
            "nextnet" => Some(Self::NextNet),
            "localnet" => Some(Self::LocalNet),
            "igor" => Some(Self::Igor),
            "esmeralda" => Some(Self::Esmeralda),
            _ => None,
        }
    }

    /// Only mainnet addresses can be paid by the pools these miners use.
    pub fn is_mainnet(&self) -> bool {
        matches!(self, Self::MainNet)
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MainNet => f.write_str("mainnet"),
            Self::StageNet => f.write_str("stagenet"),
            Self::NextNet => f.write_str("nextnet"),
            Self::LocalNet => f.write_str("localnet"),
            Self::Igor => f.write_str("igor"),
            Self::Esmeralda => f.write_str("esmeralda"),
            Self::Unknown(byte) => write!(f, "unknown network 0x{byte:02x}"),
        }
    }
}

/// Which layout the decoded payload has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressForm {
    /// View key and spend key: the form a wallet hands out.
    Dual,
    /// Spend key only.
    Single,
}

impl fmt::Display for AddressForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dual => f.write_str("dual"),
            Self::Single => f.write_str("single"),
        }
    }
}

/// What a decoded address says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressInfo {
    pub network: Network,
    /// The features bitfield: one-sided 1, interactive 2, payment id 4.
    pub features: u8,
    pub form: AddressForm,
    /// Length of the payment id carried before the checksum; 0 when absent.
    pub payment_id_len: usize,
}

impl AddressInfo {
    pub fn one_sided(&self) -> bool {
        self.features & 0x01 != 0
    }

    pub fn interactive(&self) -> bool {
        self.features & 0x02 != 0
    }

    pub fn has_payment_id(&self) -> bool {
        self.features & 0x04 != 0
    }
}

impl fmt::Display for AddressInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<&str> = Vec::new();
        if self.one_sided() {
            parts.push("one-sided");
        }
        if self.interactive() {
            parts.push("interactive");
        }
        if self.has_payment_id() {
            parts.push("payment id");
        }
        if self.features & !0b111 != 0 {
            parts.push("unknown feature bits");
        }
        if parts.is_empty() {
            parts.push("no features");
        }
        write!(f, "{}, {}", self.form, parts.join(" + "))?;
        if self.payment_id_len > 0 {
            write!(f, ", {} byte payment id", self.payment_id_len)?;
        }
        Ok(())
    }
}

/// Which coin a pool pays, and on which network for Tari. xtminer mines Tari
/// and Monero from the same binary; edgecase is Tari only, on whichever
/// network its node runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutCoin {
    /// A Tari address for this network.
    Tari(Network),
    Monero,
}

impl fmt::Display for PayoutCoin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tari(network) => write!(f, "Tari on {network}"),
            Self::Monero => f.write_str("Monero"),
        }
    }
}

/// Which Monero address shape a string has. The checksum is not verified:
/// Monero addresses are Keccak-based and the pool rejects a bad one at login,
/// which is not the silent failure the Tari format has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoneroForm {
    /// 95 characters starting with 4.
    Standard,
    /// 106 characters starting with 4.
    Integrated,
    /// 95 characters starting with 8.
    Subaddress,
}

impl fmt::Display for MoneroForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Standard => f.write_str("standard"),
            Self::Integrated => f.write_str("integrated"),
            Self::Subaddress => f.write_str("subaddress"),
        }
    }
}

/// What a Monero-shaped address says about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoneroInfo {
    pub form: MoneroForm,
    pub chars: usize,
}

impl fmt::Display for MoneroInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}, {} characters", self.form, self.chars)
    }
}

/// Why a string is not a usable payout address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressProblem {
    Empty,
    /// Tari also displays addresses as emoji; pools take the base58 form.
    EmojiForm,
    /// Tari also accepts a hex encoding; pools take the base58 form.
    HexForm,
    /// A character outside the base58 alphabet (0, O, I and l are excluded).
    NonBase58,
    TooShort,
    /// Decoded to a payload length no address layout has.
    BadLength(usize),
    /// The trailing DammSum does not match the bytes before it.
    Checksum,
    /// Not the shape of a Monero address either.
    NotMonero,
}

impl fmt::Display for AddressProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("no address set"),
            Self::EmojiForm => {
                f.write_str("the emoji form of a Tari address; a pool login takes the base58 form")
            }
            Self::HexForm => {
                f.write_str("the hex form of a Tari address; a pool login takes the base58 form")
            }
            Self::NonBase58 => {
                f.write_str("a character outside the base58 alphabet (0, O, I and l are not used)")
            }
            Self::TooShort => f.write_str("too short to be a Tari address"),
            Self::BadLength(bytes) => write!(
                f,
                "decodes to {bytes} bytes; a Tari address is {SINGLE_SIZE} or \
                 {DUAL_SIZE} to {} bytes",
                DUAL_SIZE + MAX_PAYMENT_ID_SIZE
            ),
            Self::Checksum => {
                f.write_str("the checksum does not match, so at least one character is wrong")
            }
            Self::NotMonero => f.write_str(
                "not a Monero address either (95 characters starting with 4 or 8, \
                 106 for an integrated one)",
            ),
        }
    }
}

/// The verdict for one address string on one pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressVerdict {
    /// A well-formed Tari address on mainnet.
    Valid(AddressInfo),
    /// A Monero address of a recognised shape.
    ValidMonero(MoneroInfo),
    /// Decodes as Tari, but on a network other than the one this rig mines.
    WrongNetwork {
        info: AddressInfo,
        expected: Network,
    },
    /// A well-formed address for the other coin: the pool pays one of them.
    WrongCoin {
        found: PayoutCoin,
        expected: PayoutCoin,
    },
    /// Does not decode at all.
    Invalid(AddressProblem),
}

impl AddressVerdict {
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid(_) | Self::ValidMonero(_))
    }

    /// One line for a check report or a console note.
    pub fn detail(&self) -> String {
        match self {
            Self::Valid(info) => {
                format!("a well-formed {} Tari address ({info})", info.network)
            }
            Self::ValidMonero(info) => {
                format!("a Monero address ({info}; the pool verifies it)")
            }
            Self::WrongNetwork { info, expected } => format!(
                "a Tari address on {}, and this rig is set to {expected}",
                info.network
            ),
            Self::WrongCoin { found, expected } => {
                format!("an address for {found}, and this pool pays {expected}")
            }
            Self::Invalid(problem) => problem.to_string(),
        }
    }

    /// How to fix a non-pass; empty when the address is fine.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::Valid(_) | Self::ValidMonero(_) => "",
            Self::WrongNetwork { .. } => {
                "Use the address the wallet shows for the network this rig mines; the two \
                 networks do not pay each other."
            }
            Self::WrongCoin { .. } => {
                "Use the address for the coin this pool pays, or point the pool at a pool \
                 for the other coin: Tari addresses start with 1, Monero with 4 or 8."
            }
            Self::Invalid(problem) => match problem {
                AddressProblem::Empty => {
                    "Set wallet_address (or re-run --wizard); a stratum pool rejects a login \
                     without one."
                }
                AddressProblem::EmojiForm | AddressProblem::HexForm => {
                    "Copy the base58 form from the wallet: it starts with 1 and is about 91 \
                     characters."
                }
                AddressProblem::NonBase58 => {
                    "Re-copy the address from the wallet rather than retyping it."
                }
                AddressProblem::TooShort | AddressProblem::BadLength(_) => {
                    "Re-copy the address from the wallet; a Tari address is about 91 characters."
                }
                AddressProblem::Checksum => {
                    "Re-copy the address from the wallet; one wrong character breaks it."
                }
                AddressProblem::NotMonero => {
                    "Re-copy the Monero address from the wallet; it is 95 characters (106 for \
                     an integrated one)."
                }
            },
        }
    }
}

/// Decode a Tari payout address. Never panics and never touches the network:
/// the pool's login reply stays the real gate.
pub fn check_tari_address(raw: &str) -> AddressVerdict {
    let text = raw.trim();
    if text.is_empty() {
        return AddressVerdict::Invalid(AddressProblem::Empty);
    }
    let body = text
        .strip_prefix("tari:")
        .or_else(|| text.strip_prefix("TARI:"))
        .unwrap_or(text)
        .trim();
    if body.is_empty() {
        return AddressVerdict::Invalid(AddressProblem::Empty);
    }
    if !body.is_ascii() {
        return AddressVerdict::Invalid(AddressProblem::EmojiForm);
    }
    if looks_like_hex(body) {
        return AddressVerdict::Invalid(AddressProblem::HexForm);
    }
    if body.len() < 3 {
        return AddressVerdict::Invalid(AddressProblem::TooShort);
    }

    let bytes = body.as_bytes();
    let Some(network_byte) = base58_digit(bytes[0]) else {
        return AddressVerdict::Invalid(AddressProblem::NonBase58);
    };
    let Some(features) = base58_digit(bytes[1]) else {
        return AddressVerdict::Invalid(AddressProblem::NonBase58);
    };
    let Some(rest) = decode_base58(&bytes[2..]) else {
        return AddressVerdict::Invalid(AddressProblem::NonBase58);
    };

    let mut data = Vec::with_capacity(rest.len() + 2);
    data.push(network_byte);
    data.push(features);
    data.extend_from_slice(&rest);

    let Some(form) = form_for_len(data.len()) else {
        return AddressVerdict::Invalid(AddressProblem::BadLength(data.len()));
    };
    let (payload, checksum) = data.split_at(data.len() - 1);
    if damm(payload) != checksum[0] {
        return AddressVerdict::Invalid(AddressProblem::Checksum);
    }

    let info = AddressInfo {
        network: Network::from_byte(network_byte),
        features,
        form,
        payment_id_len: data.len().saturating_sub(DUAL_SIZE),
    };
    if info.network.is_mainnet() {
        AddressVerdict::Valid(info)
    } else {
        AddressVerdict::WrongNetwork {
            info,
            expected: Network::MainNet,
        }
    }
}

/// Check one payout address against the coin its pool pays.
///
/// The Tari decoder runs first: it is exact, so a string it accepts is a Tari
/// address whatever the pool expects. A Monero pool then gets a shape check
/// (length and leading character), which is all the miner needs, since a bad
/// Monero address is rejected by the pool at login rather than paid into
/// nothing.
pub fn check_address(raw: &str, coin: PayoutCoin) -> AddressVerdict {
    let tari = check_tari_address(raw);

    // An unset address is unset for either coin.
    if tari == AddressVerdict::Invalid(AddressProblem::Empty) {
        return tari;
    }
    let is_tari = matches!(
        tari,
        AddressVerdict::Valid(_) | AddressVerdict::WrongNetwork { .. }
    );

    match coin {
        PayoutCoin::Tari(expected) => match tari {
            // A Tari address on the network this rig mines is the right
            // answer, whether or not that network is mainnet.
            AddressVerdict::Valid(info) | AddressVerdict::WrongNetwork { info, .. }
                if info.network == expected =>
            {
                AddressVerdict::Valid(info)
            }
            AddressVerdict::Valid(info) | AddressVerdict::WrongNetwork { info, .. } => {
                AddressVerdict::WrongNetwork { info, expected }
            }
            _ if monero_shape(raw).is_some() => AddressVerdict::WrongCoin {
                found: PayoutCoin::Monero,
                expected: coin,
            },
            other => other,
        },
        PayoutCoin::Monero => {
            if is_tari || looks_tari_shaped(raw) {
                AddressVerdict::WrongCoin {
                    found: PayoutCoin::Tari(Network::MainNet),
                    expected: PayoutCoin::Monero,
                }
            } else {
                match monero_shape(raw) {
                    Some(info) => AddressVerdict::ValidMonero(info),
                    None => AddressVerdict::Invalid(AddressProblem::NotMonero),
                }
            }
        }
    }
}

/// The `--check` row for a payout address: a pass when it decodes for the
/// coin the pool pays, a warning naming the defect otherwise. Never a
/// failure, because a pool can still accept an address this module does not
/// recognise.
pub fn check_row(wallet: &str, coin: PayoutCoin) -> Check {
    let verdict = check_address(wallet, coin);
    if verdict.is_valid() {
        Check::pass("wallet", verdict.detail())
    } else {
        Check::warn("wallet", verdict.detail(), verdict.hint())
    }
}

/// Which layout a payload of `len` bytes has, if any.
fn form_for_len(len: usize) -> Option<AddressForm> {
    if len == SINGLE_SIZE {
        Some(AddressForm::Single)
    } else if (DUAL_SIZE..=DUAL_SIZE + MAX_PAYMENT_ID_SIZE).contains(&len) {
        Some(AddressForm::Dual)
    } else {
        None
    }
}

/// The hex encoding `TariAddress::from_str` also accepts: 70 or 134
/// characters of hex, which is 35 or 67 bytes.
fn looks_like_hex(text: &str) -> bool {
    matches!(text.len(), 70 | 134) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The shape of a Monero address: 95 characters for a standard one or a
/// subaddress, 106 for an integrated one, starting with 4 (or 8 for a
/// subaddress). The checksum is Keccak-based and is left to the pool: a bad
/// Monero address fails the login loudly, which is not the silent failure the
/// Tari format has. A Tari address is about 91 characters and starts with 1,
/// so the shapes cannot overlap.
fn monero_shape(raw: &str) -> Option<MoneroInfo> {
    let text = raw.trim();
    let first = *text.as_bytes().first()?;
    let form = match (text.len(), first) {
        (95, b'4') => MoneroForm::Standard,
        (106, b'4') => MoneroForm::Integrated,
        (95, b'8') => MoneroForm::Subaddress,
        _ => return None,
    };
    Some(MoneroInfo {
        form,
        chars: text.len(),
    })
}

/// Whether a string is shaped like a Tari address even if it does not decode:
/// long, and starting with the mainnet (`1`) or Esmeralda (`f`) prefix. This
/// only decides which coin to name when the pool pays the other one.
fn looks_tari_shaped(raw: &str) -> bool {
    let text = raw.trim();
    let body = text
        .strip_prefix("tari:")
        .or_else(|| text.strip_prefix("TARI:"))
        .unwrap_or(text)
        .trim();
    body.len() >= 60 && matches!(body.as_bytes().first(), Some(b'1') | Some(b'f'))
}

fn base58_digit(byte: u8) -> Option<u8> {
    let digit = REVERSE[byte as usize];
    (digit >= 0).then_some(digit as u8)
}

/// Decode base58 with the reference crate's semantics: every leading `1` is
/// one zero byte, so a payload that starts with a zero byte survives the round
/// trip.
fn decode_base58(input: &[u8]) -> Option<Vec<u8>> {
    let zeros = input.iter().take_while(|&&b| b == b'1').count();

    // Little-endian accumulator: multiply by 58 and add the digit per byte.
    let mut acc: Vec<u8> = Vec::with_capacity(input.len());
    for &byte in &input[zeros..] {
        let mut carry = u32::from(base58_digit(byte)?);
        for slot in acc.iter_mut() {
            let value = u32::from(*slot) * 58 + carry;
            *slot = (value & 0xFF) as u8;
            carry = value >> 8;
        }
        while carry > 0 {
            acc.push((carry & 0xFF) as u8);
            carry >>= 8;
        }
    }

    let mut out = vec![0u8; zeros];
    out.extend(acc.iter().rev());
    Some(out)
}

/// DammSum over `data`, from the reference crate's `dammsum` module: add,
/// double, reduce. Detects every single substitution and every adjacent
/// transposition.
fn damm(data: &[u8]) -> u8 {
    let mut acc = 0u8;
    for &byte in data {
        acc ^= byte;
        let overflow = acc & 0x80 != 0;
        acc <<= 1;
        if overflow {
            acc ^= DAMM_MASK;
        }
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors generated from tari_common_types 6.3.0 (the BSD-3-Clause
    // reference) by building a raw payload and calling
    // TariAddress::from_bytes(..).to_base58(). The keys are zero bytes, which
    // keeps the strings short: base58 compresses leading zeros, and that is
    // exactly the case a decoder gets wrong.
    const VEC_DUAL_MAINNET_ONE_SIDED: &str =
        "1211111111111111111111111111111111111111111111111111111111111111113f";
    const VEC_DUAL_MAINNET_DEFAULT_FEATURES: &str =
        "14111111111111111111111111111111111111111111111111111111111111111148";
    const VEC_DUAL_ESMERALDA: &str =
        "f411111111111111111111111111111111111111111111111111111111111111114K";
    const VEC_DUAL_STAGENET: &str =
        "2411111111111111111111111111111111111111111111111111111111111111113f";
    const VEC_DUAL_PAYMENT_ID: &str =
        "161111111111111111111111111111111111111111111111111111111111111111kA3B2yGe348";
    const VEC_SINGLE: &str = "14111111111111111111111111111111112u";

    /// A fixture from the reference crate's own tests.
    const CRATE_FIXTURE: &str =
        "126J92Yow5y9UoRFd1DNujPmVFq9C1ZeiYWT95UKxz5Y1rzbfjtHg4SCZS1dk83ivzt3m2XRQHTaYUk9SwmyeCvy5BJ";

    #[test]
    fn donation_addresses_are_valid_mainnet() {
        // The two addresses the miner pays its donation to are the most
        // load-bearing addresses in the tree: a decoder that rejects them is
        // wrong, not strict.
        for address in [
            crate::donation::DEVELOPERS_ADDRESS,
            crate::donation::COMMUNITY_ADDRESS,
        ] {
            let verdict = check_tari_address(address);
            match &verdict {
                AddressVerdict::Valid(info) => {
                    assert_eq!(info.network, Network::MainNet);
                    assert_eq!(info.form, AddressForm::Dual);
                    assert!(info.one_sided());
                    assert_eq!(info.payment_id_len, 0);
                }
                other => panic!("donation address rejected: {other:?}"),
            }
            assert!(verdict.is_valid());
            assert!(verdict.hint().is_empty());
        }
    }

    #[test]
    fn crate_fixture_is_valid() {
        assert!(check_tari_address(CRATE_FIXTURE).is_valid());
    }

    #[test]
    fn dual_forms_decode() {
        let one_sided = check_tari_address(VEC_DUAL_MAINNET_ONE_SIDED);
        assert!(one_sided.is_valid());
        let default = check_tari_address(VEC_DUAL_MAINNET_DEFAULT_FEATURES);
        assert!(default.is_valid());
        // The wallet default is interactive plus one-sided, so a decoder that
        // only knows feature 1 rejects the address most users hold.
        match default {
            AddressVerdict::Valid(info) => {
                assert!(info.interactive());
                assert!(info.one_sided());
                assert_eq!(info.features, 3);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn other_networks_are_named_not_rejected() {
        match check_tari_address(VEC_DUAL_ESMERALDA) {
            AddressVerdict::WrongNetwork { info, .. } => {
                assert_eq!(info.network, Network::Esmeralda);
            }
            other => panic!("expected esmeralda, got {other:?}"),
        }
        match check_tari_address(VEC_DUAL_STAGENET) {
            AddressVerdict::WrongNetwork { info, .. } => {
                assert_eq!(info.network, Network::StageNet);
            }
            other => panic!("expected stagenet, got {other:?}"),
        }
    }

    #[test]
    fn the_network_is_the_rigs_own_not_mainnet() {
        // A solo node can run on esmeralda, so an esmeralda address is the
        // right answer there and a mainnet one is the warning.
        match check_address(VEC_DUAL_ESMERALDA, PayoutCoin::Tari(Network::Esmeralda)) {
            AddressVerdict::Valid(info) => assert_eq!(info.network, Network::Esmeralda),
            other => panic!("expected a valid esmeralda address, got {other:?}"),
        }
        match check_address(
            crate::donation::DEVELOPERS_ADDRESS,
            PayoutCoin::Tari(Network::Esmeralda),
        ) {
            AddressVerdict::WrongNetwork { info, expected } => {
                assert_eq!(info.network, Network::MainNet);
                assert_eq!(expected, Network::Esmeralda);
            }
            other => panic!("expected a wrong-network verdict, got {other:?}"),
        }
    }

    #[test]
    fn payment_id_and_single_forms_are_valid() {
        // Both are addresses a wallet or an exchange can hand out, so a check
        // that warns on them teaches the user to ignore it.
        match check_tari_address(VEC_DUAL_PAYMENT_ID) {
            AddressVerdict::Valid(info) => {
                assert_eq!(info.payment_id_len, 8);
                assert!(info.has_payment_id());
            }
            other => panic!("expected a valid payment-id address, got {other:?}"),
        }
        match check_tari_address(VEC_SINGLE) {
            AddressVerdict::Valid(info) => assert_eq!(info.form, AddressForm::Single),
            other => panic!("expected a valid single address, got {other:?}"),
        }
    }

    #[test]
    fn prefix_and_surrounding_space_are_accepted() {
        // Both are pasted forms: the URI prefix is what the config documents,
        // and a copy out of a terminal carries whitespace.
        let padded = format!("  tari:{} \n", crate::donation::DEVELOPERS_ADDRESS);
        assert!(check_tari_address(&padded).is_valid());
    }

    #[test]
    fn emoji_and_hex_forms_are_named() {
        let emoji = "🐢🌊🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢🐢💔";
        assert_eq!(
            check_tari_address(emoji),
            AddressVerdict::Invalid(AddressProblem::EmojiForm)
        );
        let hex = "00".repeat(67);
        assert_eq!(
            check_tari_address(&hex),
            AddressVerdict::Invalid(AddressProblem::HexForm)
        );
    }

    #[test]
    fn broken_strings_are_rejected_with_a_reason() {
        assert_eq!(
            check_tari_address(""),
            AddressVerdict::Invalid(AddressProblem::Empty)
        );
        assert_eq!(
            check_tari_address("   "),
            AddressVerdict::Invalid(AddressProblem::Empty)
        );
        assert_eq!(
            check_tari_address("tari:"),
            AddressVerdict::Invalid(AddressProblem::Empty)
        );
        assert_eq!(
            check_tari_address("12"),
            AddressVerdict::Invalid(AddressProblem::TooShort)
        );
        // '0' and 'O' are not in the base58 alphabet, which is the mistake a
        // hand-typed address makes.
        let with_zero = format!("{}0", &crate::donation::DEVELOPERS_ADDRESS[..20]);
        assert_eq!(
            check_tari_address(&with_zero),
            AddressVerdict::Invalid(AddressProblem::NonBase58)
        );
    }

    #[test]
    fn truncation_and_extension_are_rejected() {
        let address = crate::donation::DEVELOPERS_ADDRESS;
        assert!(!check_tari_address(&address[..address.len() - 1]).is_valid());
        let extended = format!("{address}1");
        assert!(!check_tari_address(&extended).is_valid());
        let dropped = format!("{}{}", &address[..40], &address[41..]);
        assert!(!check_tari_address(&dropped).is_valid());
    }

    #[test]
    fn single_character_errors_are_caught() {
        // Mutation figures behind the checksum: an 8-bit DammSum catches every
        // adjacent transposition and all but the collision rate of single
        // substitutions.
        let address = crate::donation::DEVELOPERS_ADDRESS;
        let chars: Vec<char> = address.chars().collect();

        let mut substitutions = 0usize;
        let mut accepted = 0usize;
        for position in 0..chars.len() {
            for &replacement in ALPHABET {
                let replacement = replacement as char;
                if replacement == chars[position] {
                    continue;
                }
                let mut candidate = chars.clone();
                candidate[position] = replacement;
                let candidate: String = candidate.into_iter().collect();
                substitutions += 1;
                if check_tari_address(&candidate).is_valid() {
                    accepted += 1;
                }
            }
        }
        assert!(
            accepted * 200 < substitutions,
            "{accepted} of {substitutions} substitutions still decode, expected under 0.5%"
        );

        let mut transpositions = 0usize;
        for position in 0..chars.len() - 1 {
            if chars[position] == chars[position + 1] {
                continue;
            }
            let mut candidate = chars.clone();
            candidate.swap(position, position + 1);
            let candidate: String = candidate.into_iter().collect();
            transpositions += 1;
            assert!(
                !check_tari_address(&candidate).is_valid(),
                "transposition at {position} still decodes"
            );
        }
        assert!(transpositions > 80, "expected most positions to transpose");
    }

    #[test]
    fn coin_decides_which_address_is_right() {
        // xtminer mines Tari and Monero from one binary, so the same string is
        // right on one pool and wrong on the other. The check must follow the
        // pool, not the format.
        let tari = crate::donation::DEVELOPERS_ADDRESS;
        let monero = format!("4{}", "A".repeat(94));
        let integrated = format!("4{}", "A".repeat(105));
        let subaddress = format!("8{}", "A".repeat(94));

        assert!(check_address(tari, PayoutCoin::Tari(Network::MainNet)).is_valid());
        match check_address(tari, PayoutCoin::Monero) {
            AddressVerdict::WrongCoin { found, expected } => {
                assert_eq!(found, PayoutCoin::Tari(Network::MainNet));
                assert_eq!(expected, PayoutCoin::Monero);
            }
            other => panic!("expected a wrong-coin verdict, got {other:?}"),
        }

        match check_address(&monero, PayoutCoin::Monero) {
            AddressVerdict::ValidMonero(info) => {
                assert_eq!(info.form, MoneroForm::Standard);
                assert_eq!(info.chars, 95);
            }
            other => panic!("expected a valid Monero address, got {other:?}"),
        }
        match check_address(&integrated, PayoutCoin::Monero) {
            AddressVerdict::ValidMonero(info) => assert_eq!(info.form, MoneroForm::Integrated),
            other => panic!("expected a valid integrated address, got {other:?}"),
        }
        match check_address(&subaddress, PayoutCoin::Monero) {
            AddressVerdict::ValidMonero(info) => assert_eq!(info.form, MoneroForm::Subaddress),
            other => panic!("expected a valid subaddress, got {other:?}"),
        }
        match check_address(&monero, PayoutCoin::Tari(Network::MainNet)) {
            AddressVerdict::WrongCoin { found, expected } => {
                assert_eq!(found, PayoutCoin::Monero);
                assert_eq!(expected, PayoutCoin::Tari(Network::MainNet));
            }
            other => panic!("expected a wrong-coin verdict, got {other:?}"),
        }
    }

    #[test]
    fn monero_pool_rejects_a_typo_and_names_the_shape() {
        // A Monero pool cannot checksum-verify here, so a wrong length is
        // reported as a shape problem rather than a Tari defect.
        let short = format!("4{}", "A".repeat(90));
        assert_eq!(
            check_address(&short, PayoutCoin::Monero),
            AddressVerdict::Invalid(AddressProblem::NotMonero)
        );
        // An unset address stays unset whichever coin the pool pays.
        assert_eq!(
            check_address("  ", PayoutCoin::Monero),
            AddressVerdict::Invalid(AddressProblem::Empty)
        );
    }

    #[test]
    fn payload_length_window_matches_the_reference() {
        // 35 (single) and 67..=67+256 (dual with an optional payment id).
        assert_eq!(form_for_len(34), None);
        assert_eq!(form_for_len(35), Some(AddressForm::Single));
        assert_eq!(form_for_len(36), None);
        assert_eq!(form_for_len(66), None);
        assert_eq!(form_for_len(67), Some(AddressForm::Dual));
        assert_eq!(form_for_len(67 + 256), Some(AddressForm::Dual));
        assert_eq!(form_for_len(67 + 257), None);
    }

    #[test]
    fn check_row_warns_but_never_fails() {
        // The pool's login reply is the real gate, so a bad address must not
        // block a run.
        let row = check_row("not-an-address", PayoutCoin::Tari(Network::MainNet));
        assert_eq!(row.status, crate::onboard::Status::Warn);
        assert!(!row.hint.is_empty());
        let row = check_row(
            crate::donation::DEVELOPERS_ADDRESS,
            PayoutCoin::Tari(Network::MainNet),
        );
        assert_eq!(row.status, crate::onboard::Status::Pass);
        assert!(row.hint.is_empty());
    }
}
