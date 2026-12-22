//! Persistent storage helpers for the Williams contract.
//!
//! All will state lives in persistent storage keyed by a `DataKey`. Owner and
//! beneficiary indexes are maintained as `Vec<u64>` of will ids so the
//! contract can answer `get_wills_by_owner` / `get_wills_by_beneficiary`
//! without an off-chain indexer. Guardian votes are tracked per
//! `(will_id, guardian)` pair with a timestamp so they can expire over time,
//! and cleared independently when a guardian-release cycle resets.

use soroban_sdk::{contracttype, panic_with_error, Address, Env, Map, Val, Vec};

use crate::errors::WillError;
use crate::migration;
use crate::types::{
    Beneficiary, GuardianVoteReason, ProtocolStats, ProtocolStatsChunk, TokenLockedBalance, Will,
    WillStatus, WillStatusTransition,
};

/// Number of ledgers in one calendar day, assuming a **5-second average ledger
/// close time** on the Stellar network.
///
/// ```text
/// 86,400 seconds/day ÷ 5 seconds/ledger = 17,280 ledgers/day
/// ```
///
/// ## What to change if the network's close time shifts
///
/// If Stellar's average close time moves away from 5 seconds (it has drifted
/// historically as the network has evolved), update this constant to reflect
/// the new average:
///
/// ```text
/// new_value = 86_400 / new_average_close_time_in_seconds
/// ```
///
/// The change automatically propagates to `LIFETIME_THRESHOLD` and
/// `BUMP_AMOUNT` below, keeping the wall-clock safety margin intact without
/// requiring any further edits.
///
/// A redeployment is required to activate the updated value, because this
/// constant is compiled into the `.wasm` binary and is not configurable at
/// runtime.
///
/// ## Safety margin against close-time drift
///
/// `LIFETIME_THRESHOLD` and `BUMP_AMOUNT` are expressed as multiples of
/// `DAY_IN_LEDGERS` (30 days and 60 days respectively). This wide margin
/// deliberately over-provisions storage rent so that moderate close-time
/// drift — e.g. the average moving from 5 s to 6 s — does not immediately
/// imperil active wills: the bumped TTL would still cover roughly 50 real
/// days instead of 60, which is more than enough runway to notice and redeploy.
/// Only a sustained, large deviation (close time roughly doubling) would
/// shrink the effective window below a safe threshold.
pub const DAY_IN_LEDGERS: u32 = 17_280; // 86_400 s/day ÷ 5 s/ledger

/// Extend TTL once remaining lifetime drops below this many ledgers (~30 days
/// at the current 5-second close time; see `DAY_IN_LEDGERS` for how to adjust
/// this if the network's average close time changes).
pub const LIFETIME_THRESHOLD: u32 = DAY_IN_LEDGERS * 30;

/// Extend TTL out to this many ledgers when a bump is triggered (~60 days at
/// the current 5-second close time; see `DAY_IN_LEDGERS` for adjustment
/// guidance and the rationale for the extra safety margin).
pub const BUMP_AMOUNT: u32 = DAY_IN_LEDGERS * 60;

/// Seconds in a day, used to convert day-denominated expiry windows.
const SECONDS_PER_DAY: u64 = 86_400;

/// Current on-chain schema version stamped into every `Will`.
///
/// This is the **single source of truth** for the schema version. It lives
/// here, next to the `DataKey` enum and the save/load helpers that write
/// `Will::schema_version`, and is re-exported at the crate root as
/// `crate::CURRENT_SCHEMA_VERSION` so entry points and tests have one
/// import path.
///
/// Bump this constant only together with an actual v(n) -> v(n + 1)
/// transformation in `WillContract::migrate_will`; a bump on its own would
/// make `migrate_will` no-op on every will and the version stamp would stop
/// meaning anything (#367).
#[allow(dead_code)]
pub const CURRENT_SCHEMA_VERSION: u32 = 3;

#[contracttype]
#[derive(Clone)]
pub(crate) enum DataKey {
    /// Monotonically increasing counter used to allocate will ids.
    NextWillId,
    /// Aggregate protocol statistics tracked on-chain.
    ProtocolStats,
    /// Active will count counter.
    ActiveWillCount,
    /// Set when a repair has rebuilt all token totals from the live wills.
    LockedTotalsRebuilt,
    /// List of distinct tokens currently with active locked balances in the protocol.
    ProtocolTokens,
    /// Discrete total locked amount for a single token across the protocol.
    TotalLocked(Address),
    /// Monotonic mutation epoch incremented whenever a will is saved or archived (#462).
    StatsEpoch,
    /// Full state of a will, keyed by its id.
    Will(u64),
    /// List of will ids owned by an address.
    OwnerWills(Address),
    /// Discovery alias installed by portfolio migration (#207): maps the
    /// authorization owner to the address whose indexes now hold its wills.
    /// Authorization is never redirected — only index/discovery lookups are.
    OwnerDiscoveryAlias(Address),
    /// List of will ids an address is named as a beneficiary of.
    BeneficiaryWills(Address),
    /// List of will ids an address is currently assigned as a guardian of (#443).
    GuardianWills(Address),
    /// A guardian's vote record: stores `(timestamp, reason)` for time-weighted expiry.
    GuardianVote(u64, Address),
    /// A guardian's cancel-trigger vote record: separate namespace so release
    /// votes and cancel votes cannot interfere with each other.
    GuardianCancelVote(u64, Address),
    /// Audit trail of status transitions for a will.
    WillHistory(u64),
    /// Monotonically increasing counter of history entries ever appended for
    /// a will, used to stamp [`crate::types::WillStatusTransition::seq`]
    /// (#500). Kept apart from the `WillHistory` vector itself so it survives
    /// `MAX_HISTORY_ENTRIES` trimming unchanged -- the counter only ever goes
    /// up, regardless of how many old entries have been dropped from the
    /// front of the trail.
    WillHistorySeq(u64),
    /// Archived state of a will that has been Released or Cancelled.
    ArchivedWill(u64),
    /// Global index of all wills currently in `Triggered` status,
    /// used for efficient keeper/discovery queries.
    TriggeredWills,
    /// An amount of `token` still owed to `recipient` from `will_id`'s
    /// `distribute()` call, because the transfer failed at the time (#459).
    /// Removed once `retry_failed_payout` successfully delivers it. Entirely
    /// independent of the `Will` record's own lifecycle — a retry never
    /// re-reads or re-validates the will, so it still succeeds even if the
    /// will has since been archived.
    FailedPayout(u64, Address, Address),
    /// Per-owner, per-status index: the list of will ids owned by `address`
    /// that currently carry `status` (#77).
    ///
    /// Maintained alongside `OwnerWills` so that
    /// `get_wills_by_owner_and_status` / `get_owner_status_page` can
    /// look up only the relevant subset of ids instead of scanning every will
    /// the owner has ever created. The footprint is `O(|wills in status|)`
    /// per read instead of `O(|all owner wills|)`.
    OwnerStatusWills(Address, WillStatus),
}

/// The data stored for each guardian vote: the Unix timestamp when the vote
/// was cast and the reason code the guardian provided.
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardianVoteRecord {
    pub timestamp: u64,
    pub reason: GuardianVoteReason,
}

/// Allocates and returns the next available will id, starting at `1`.
///
/// Also extends the contract instance's TTL on every call so the `NextWillId`
/// counter — and all other instance-storage entries — stay live for at least
/// [`LIFETIME_THRESHOLD`] more ledgers, with a bump to [`BUMP_AMOUNT`] when
/// that threshold is crossed. These constants mirror the values used for every
/// persistent-storage entry in the contract so the instance lifecycle is
/// managed consistently with the rest of the on-chain state.
/// Extends the contract instance storage TTL using [`LIFETIME_THRESHOLD`] and [`BUMP_AMOUNT`].
///
/// Refreshes the instance entry on high-frequency state-mutating entrypoints (check_in,
/// batch_check_in, top_up, trigger_will) and lifecycle events so that active wills keep
/// the parent contract instance alive even when no new wills are being created.
pub fn bump_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

pub fn next_will_id(env: &Env) -> u64 {
    let key = DataKey::NextWillId;
    let current: u64 = env.storage().instance().get(&key).unwrap_or(0);
    let next = current + 1;
    env.storage().instance().set(&key, &next);
    // Keep the contract instance alive for as long as the longest-lived will
    // it could ever serve.
    bump_instance_ttl(env);
    next
}

/// Reads the total locked balance for a specific token from its discrete storage entry.
pub fn get_total_locked(env: &Env, token: &Address) -> i128 {
    let key = DataKey::TotalLocked(token.clone());
    if let Some(val) = env.storage().persistent().get(&key) {
        val
    } else if env.storage().instance().has(&DataKey::LockedTotalsRebuilt) {
        0
    } else if let Some(val) = env.storage().instance().get(&key) {
        val
    } else if let Some(stats) = env
        .storage()
        .instance()
        .get::<_, ProtocolStats>(&DataKey::ProtocolStats)
    {
        for entry in stats.total_locked_by_token.iter() {
            if entry.token == *token {
                return entry.total_locked;
            }
        }
        0
    } else {
        0
    }
}

/// Reads the exact protocol-wide locked total for a single `token`.
///
/// This is the bounded, single-asset counterpart of [`get_protocol_stats`]:
/// it never enumerates the global token directory, so its read footprint does
/// not grow with the number of distinct tokens the protocol has ever tracked.
///
/// # Semantics
///
/// - A token with a non-zero locked total returns that exact total.
/// - A token with **no** recorded total — never seen, fully released, or
///   unknown to the protocol — returns `0`. Absent and zero are therefore
///   indistinguishable, which matches how [`get_protocol_stats`] omits
///   zero-total tokens from its result.
///
/// # Storage touched
///
/// The primary read is the discrete `DataKey::TotalLocked(token)` persistent
/// entry. The legacy fallbacks in [`get_total_locked`] (the
/// `LockedTotalsRebuilt` marker, a legacy instance-storage total, and the
/// pre-migration `ProtocolStats` snapshot) are consulted only when that entry
/// is absent, so the result always agrees with the aggregate API after
/// authority corrections.
pub fn get_total_locked_by_token(env: &Env, token: &Address) -> i128 {
    get_total_locked(env, token)
}

/// Sets the total locked balance for a specific token in discrete persistent storage.
pub fn set_total_locked(env: &Env, token: &Address, amount: i128) {
    let key = DataKey::TotalLocked(token.clone());
    if amount != 0 {
        env.storage().persistent().set(&key, &amount);
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    } else {
        env.storage().persistent().remove(&key);
    }
}

/// Refreshes the TTL of a `TotalLocked(token)` entry if it exists and is non-zero.
///
/// # Maintenance Policy
///
/// Discrete `TotalLocked(token)` entries are created when their values change (`set_total_locked`,
/// `adjust_locked_value`). Read-only operations like `check_in` and `get_total_locked` do not
/// refresh the entry's TTL, so a long-lived will with a stable token balance can see its
/// aggregate record expire to network archival even though the will itself remains active.
///
/// This function implements a **bounded keepalive policy** for active token aggregates:
///
/// 1. **During active maintenance** (`check_in`, emergency check-ins): call `refresh_total_locked_ttl`
///    for every token in the will's balances. This ensures that active wills keep their token
///    aggregates alive as long as they remain active.
/// 2. **Zero/inactive aggregates**: if a token's total is zero or the entry does not exist in
///    persistent storage, the function returns without action. This prevents unnecessary
///    writes for inactive aggregates.
/// 3. **Bounded cost**: the function performs a single read + conditional write per token,
///    linear in the will's token count (capped at `MAX_TOKENS = 10`), so the cost is
///    constant and does not scale with protocol size.
///
/// # Rationale
///
/// - Calls during status transitions that **change state** (`create_will`, `top_up`, `cancel_will`,
///   `release_inheritance`) already refresh TTL via `adjust_locked_value`, so no additional
///   call is needed there.
/// - Calls during **read-like operations** (`get_total_locked`, `get_protocol_stats`) do not
///   refresh; this is intentional (they should be read-only and not pay write overhead).
/// - Calls during **periodic maintenance** (`check_in`, `emergency_checkin`, any scheduled
///   refresh operation) should refresh to keep active aggregates current, since the will itself
///   is demonstrably live at those moments.
/// - A will that is `Active` or `Triggered` but has never moved its tokens (balances unchanged,
///   no top-ups, no cancellations) would otherwise have a `TotalLocked` entry that expires
///   independently of the will, eventually becoming inaccessible (archived on-chain), though
///   the will's balances and the protocol statistics remain correct at query time.
pub fn refresh_total_locked_ttl(env: &Env, token: &Address) {
    let key = DataKey::TotalLocked(token.clone());
    // Attempt to read the entry from persistent storage. Only refresh TTL if it exists
    // and is non-zero (zero entries are always removed, not stored).
    if let Some(amount) = env.storage().persistent().get::<_, i128>(&key) {
        if amount != 0 {
            env.storage()
                .persistent()
                .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
        }
    }
}

/// Refreshes the TTL of all `TotalLocked(token)` entries for every token in a will's balances.
///
/// **Intended usage**: call this during active maintenance operations (e.g. `check_in`,
/// `emergency_checkin`) to keep an active will's token aggregates alive.
///
/// For each token in `balances` whose aggregate entry exists and is non-zero, this function
/// extends its TTL to `(LIFETIME_THRESHOLD, BUMP_AMOUNT)` without modifying the balance value.
/// If the entry does not exist or is zero, it is skipped (no write).
///
/// # Cost
///
/// O(N) in the number of distinct tokens in `balances`, where N <= `MAX_TOKENS` (capped at 10).
/// Each token requires one persistent read + one conditional extend_ttl operation.
pub fn refresh_total_locked_ttl_for_balances(env: &Env, balances: &Map<Address, i128>) {
    for (token, _) in balances.iter() {
        refresh_total_locked_ttl(env, &token);
    }
}

/// Loads the list of tokens with active locked balances.
pub fn get_protocol_tokens(env: &Env) -> Vec<Address> {
    if let Some(tokens) = env.storage().instance().get(&DataKey::ProtocolTokens) {
        tokens
    } else if let Some(stats) = env
        .storage()
        .instance()
        .get::<_, ProtocolStats>(&DataKey::ProtocolStats)
    {
        let mut tokens = Vec::new(env);
        for entry in stats.total_locked_by_token.iter() {
            tokens.push_back(entry.token);
        }
        tokens
    } else {
        Vec::new(env)
    }
}

/// Gets the current active will count.
pub fn get_active_will_count(env: &Env) -> u64 {
    if let Some(count) = env.storage().instance().get(&DataKey::ActiveWillCount) {
        count
    } else if let Some(stats) = env
        .storage()
        .instance()
        .get::<_, ProtocolStats>(&DataKey::ProtocolStats)
    {
        stats.active_will_count
    } else {
        0
    }
}

/// Sets the current active will count.
pub fn set_active_will_count(env: &Env, count: u64) {
    env.storage()
        .instance()
        .set(&DataKey::ActiveWillCount, &count);
}

/// Loads the current protocol statistics from instance and persistent storage.
///
/// Reconstructed from discrete `DataKey::TotalLocked(Address)` entries at query time
/// for backward compatibility with external callers and SDK clients.
pub fn get_protocol_stats(env: &Env) -> ProtocolStats {
    let active_will_count = get_active_will_count(env);
    let tokens = get_protocol_tokens(env);
    let mut total_locked_by_token = Vec::new(env);
    for token in tokens.iter() {
        let total = get_total_locked(env, &token);
        if total != 0 {
            total_locked_by_token.push_back(TokenLockedBalance {
                token,
                total_locked: total,
            });
        }
    }
    ProtocolStats {
        active_will_count,
        total_locked_by_token,
    }
}

/// Replaces all protocol statistics with an authoritative rebuild.
pub fn save_protocol_stats(env: &Env, stats: &ProtocolStats) {
    set_active_will_count(env, stats.active_will_count);
    let old_tokens = get_protocol_tokens(env);
    for token in old_tokens.iter() {
        env.storage()
            .persistent()
            .remove(&DataKey::TotalLocked(token.clone()));
        env.storage()
            .instance()
            .remove(&DataKey::TotalLocked(token));
    }
    let mut tokens = Vec::new(env);
    for entry in stats.total_locked_by_token.iter() {
        if entry.total_locked != 0 {
            tokens.push_back(entry.token.clone());
            set_total_locked(env, &entry.token, entry.total_locked);
        }
    }
    env.storage()
        .instance()
        .set(&DataKey::ProtocolTokens, &tokens);
    env.storage().instance().remove(&DataKey::ProtocolStats);
    // Old instance totals outside the token index cannot be enumerated here.
    env.storage()
        .instance()
        .set(&DataKey::LockedTotalsRebuilt, &true);
}

/// Counts distinct tokens whose non-zero locked total differs between `before`
/// and `after`, including tokens added or dropped by a repair.
pub fn count_changed_token_totals(before: &ProtocolStats, after: &ProtocolStats) -> u32 {
    let mut changed: u32 = 0;
    for b in before.total_locked_by_token.iter() {
        let after_total = after
            .total_locked_by_token
            .iter()
            .find(|a| a.token == b.token)
            .map(|a| a.total_locked)
            .unwrap_or(0);
        if b.total_locked != after_total {
            changed += 1;
        }
    }
    for a in after.total_locked_by_token.iter() {
        if !before
            .total_locked_by_token
            .iter()
            .any(|b| b.token == a.token)
            && a.total_locked != 0
        {
            changed += 1;
        }
    }
    changed
}

/// Increments the active-will counter by one.
pub fn increment_active_will_count(env: &Env) {
    let count = get_active_will_count(env);
    set_active_will_count(env, count + 1);
}

/// Decrements the active-will counter by one if it is greater than zero.
pub fn decrement_active_will_count(env: &Env) {
    let count = get_active_will_count(env);
    if count > 0 {
        set_active_will_count(env, count - 1);
    }
}

/// Checked addition for `i128` monetary accumulations (balances, per-token
/// totals, owner statistics).
///
/// Two individually representable `i128` amounts need not have a representable
/// sum, and release builds enable overflow checks, so a raw `a + b` on
/// accounting values aborts the whole transaction with an opaque host
/// arithmetic trap. Every monetary accumulation in the contract routes through
/// this helper instead, so an unrepresentable sum surfaces as the stable,
/// documented [`WillError::BalanceOverflow`] error (#246).
///
/// Callers must perform the checked add **before** any external transfer or
/// state write, so a rejected update leaves custody and index state untouched.
pub fn checked_add_balance(a: i128, b: i128) -> Result<i128, WillError> {
    a.checked_add(b).ok_or(WillError::BalanceOverflow)
}

/// Adds or subtracts a token amount from the protocol's locked-balance totals.
///
/// Refactored to operate directly on `DataKey::TotalLocked(Address)` in persistent storage,
/// eliminating vector scans and instance storage serialization overhead, keeping
/// per-transaction read/write footprint and gas consumption constant regardless of the
/// number of distinct tokens used in the protocol.
///
/// The accumulation is checked: an unrepresentable total returns
/// [`WillError::BalanceOverflow`] before any storage write, so a rejected
/// adjustment leaves the protocol totals and token index unchanged (#246).
pub fn adjust_locked_value(env: &Env, token: &Address, delta: i128) -> Result<(), WillError> {
    if delta == 0 {
        return Ok(());
    }
    let key = DataKey::TotalLocked(token.clone());
    let current = get_total_locked(env, token);
    let next_total = checked_add_balance(current, delta)?;
    if next_total != 0 {
        env.storage().persistent().set(&key, &next_total);
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
        if current == 0 {
            let mut tokens = get_protocol_tokens(env);
            if !tokens.contains(token.clone()) {
                tokens.push_back(token.clone());
                env.storage()
                    .instance()
                    .set(&DataKey::ProtocolTokens, &tokens);
            }
        }
    } else {
        env.storage().persistent().remove(&key);
        let tokens = get_protocol_tokens(env);
        let instance = env.storage().instance();
        if !instance.has(&DataKey::LockedTotalsRebuilt) {
            instance.remove(&key);
            // Preserve the remaining snapshot totals for tokens that have
            // yet to migrate to discrete storage.
            if let Some(mut stats) = instance.get::<_, ProtocolStats>(&DataKey::ProtocolStats) {
                let mut remaining = Vec::new(env);
                for entry in stats.total_locked_by_token.iter() {
                    if entry.token != *token {
                        remaining.push_back(entry);
                    }
                }
                stats.total_locked_by_token = remaining;
                instance.set(&DataKey::ProtocolStats, &stats);
            }
        }
        let mut updated = Vec::new(env);
        for t in tokens.iter() {
            if t != *token {
                updated.push_back(t);
            }
        }
        env.storage()
            .instance()
            .set(&DataKey::ProtocolTokens, &updated);
    }
    Ok(())
}

/// Applies `sign * amount` to the protocol's locked totals for every entry in
/// a will's `balances` map. Use `1` when balances enter the contract and `-1`
/// when they leave it (release, cancellation), so multi-token wills keep the
/// per-token totals in sync with [`recompute_protocol_stats`].
///
/// Returns [`WillError::BalanceOverflow`] if any per-token total would be
/// unrepresentable; the caller's transaction then rolls back every earlier
/// adjustment in the same call, so the totals stay consistent (#246).
pub fn adjust_locked_for_balances(
    env: &Env,
    balances: &Map<Address, i128>,
    sign: i128,
) -> Result<(), WillError> {
    for (token, amount) in balances.iter() {
        if amount != 0 {
            let delta = checked_add_balance(0, sign * amount)?;
            adjust_locked_value(env, &token, delta)?;
        }
    }
    Ok(())
}

/// Returns `true` when a will in `status` still counts towards
/// `ProtocolStats::active_will_count` and `total_locked_by_token`.
pub fn is_live_status(status: WillStatus) -> bool {
    matches!(
        status,
        WillStatus::PendingConfirmation | WillStatus::Active | WillStatus::Triggered
    )
}

/// Maximum number of wills a single [`recompute_protocol_stats_chunk`] call
/// may scan (#242).
///
/// Each will in the range costs one persistent-storage read, and Soroban caps
/// a transaction's ledger read footprint (40 entries) and CPU instructions.
/// A `batch_size` above this cap is rejected with
/// [`WillError::InvalidChunkSize`] rather than silently clamped, so an
/// off-chain audit client cannot believe it scanned more ids than it did.
pub const MAX_STATS_CHUNK_SIZE: u32 = 20;

/// Reads a `DataKey::Will` entry through the schema-compatible decoder.
///
/// Every read of a will entry in this module goes through here so a legacy
/// layout is decoded into the current `Will` shape before use (issue #177).
/// A missing key stays `None`; a present key that matches no known layout
/// panics with `UnsupportedSchemaVersion` instead of being silently skipped
/// or converted into a bogus "not found".
fn decode_will_entry(env: &Env, id: u64) -> Option<Will> {
    let raw: Option<Val> = env.storage().persistent().get(&DataKey::Will(id));
    match raw {
        None => None,
        Some(raw) => match migration::decode_will(env, &raw) {
            Ok(will) => Some(will),
            Err(err) => panic_with_error!(env, err),
        },
    }
}

/// Recomputes protocol statistics across a bounded range of will IDs:
/// `[start_id, start_id + batch_size)`.
///
/// Returns `(chunk_stats, next_id, is_complete)`:
/// - `chunk_stats`: live will counts and balance totals accumulated within this range.
/// - `next_id`: next will ID to query in subsequent chunks.
/// - `is_complete`: true if `last_id` has been reached.
///
/// # Argument semantics (#242)
///
/// - `batch_size` must be in `1..=MAX_STATS_CHUNK_SIZE`. A zero size is
///   rejected with [`WillError::InvalidChunkSize`] — it can never report a
///   populated registry as fully scanned — and a size above the cap is
///   rejected rather than clamped.
/// - `start_id` is inclusive. `start_id == 0` is treated as `1`, the first
///   id ever allocated. A `start_id` beyond the last allocated id yields an
///   empty chunk that reports completion.
/// - The end id is computed with checked arithmetic and clamped to
///   `last_id`, so a large `start_id`/`batch_size` pair can never overflow.
/// - The continuation cursor is `end_id + 1`, computed with checked
///   arithmetic: at `u64::MAX` the chunk reports completion instead of
///   wrapping to `0`.
///
/// # Transaction limit constraints
/// Soroban imposes strict per-transaction limits on ledger read footprints (maximum 40
/// read entries) and CPU instructions. Recomputing across all wills in a single transaction
/// will exceed the transaction footprint budget once `last_id` exceeds a few dozen wills.
/// For on-chain execution, callers must use chunked execution with a bounded `batch_size`
/// (at most [`MAX_STATS_CHUNK_SIZE`]).
/// Returns the current statistics mutation epoch (#462).
pub fn get_stats_epoch(env: &Env) -> u64 {
    env.storage()
        .instance()
        .get(&DataKey::StatsEpoch)
        .unwrap_or(0)
}

/// Increments the statistics mutation epoch so paginated stats scans can
/// detect intervening will creations, updates, or archivals (#462).
fn bump_stats_epoch(env: &Env) {
    let next = get_stats_epoch(env).wrapping_add(1);
    env.storage().instance().set(&DataKey::StatsEpoch, &next);
}

/// Recomputes protocol statistics across a bounded range of will IDs and
/// returns the snapshot boundary `(last_id, stats_epoch)` alongside the chunk
/// cursor (#462).
pub fn recompute_protocol_stats_chunk_snapshot(
    env: &Env,
    start_id: u64,
    batch_size: u32,
) -> Result<ProtocolStatsChunk, WillError> {
    let last_id: u64 = env
        .storage()
        .instance()
        .get(&DataKey::NextWillId)
        .unwrap_or(0);
    let stats_epoch = get_stats_epoch(env);

    if start_id > last_id || batch_size == 0 {
        return Ok(ProtocolStatsChunk {
            stats: ProtocolStats {
                active_will_count: 0,
                total_locked_by_token: Vec::new(env),
            },
            next_id: start_id,
            is_complete: true,
            last_id,
            stats_epoch,
        });
    }

    // Subtraction-first: `batch_size >= 1`, so `batch_size - 1` cannot
    // underflow, and the checked add cannot trap on a huge `start_id`.
    let span = (batch_size as u64) - 1;
    let end_id = match start_id.checked_add(span) {
        Some(raw_end) => raw_end.min(last_id),
        None => last_id,
    };

    let mut active_will_count: u64 = 0;
    let mut totals: Map<Address, i128> = Map::new(env);
    let mut id = start_id;

    while id <= end_id {
        if let Some(will) = decode_will_entry(env, id) {
            if is_live_status(will.status) {
                active_will_count += 1;
                for (token, amount) in will.balances.iter() {
                    let prev = totals.get(token.clone()).unwrap_or(0);
                    let next = checked_add_balance(prev, amount)?;
                    totals.set(token, next);
                }
            }
        }
        if id == end_id {
            break;
        }
        id += 1;
    }

    let mut total_locked_by_token = Vec::new(env);
    for (token, total) in totals.iter() {
        total_locked_by_token.push_back(TokenLockedBalance {
            token,
            total_locked: total,
        });
    }

    // Continuation cursor: completion at `u64::MAX` rather than wrapping.
    let (next_id, is_complete) = match end_id.checked_add(1) {
        Some(next) => (next, next > last_id),
        None => (end_id, true),
    };

    Ok(ProtocolStatsChunk {
        stats: ProtocolStats {
            active_will_count,
            total_locked_by_token,
        },
        next_id,
        is_complete,
        last_id,
        stats_epoch,
    })
}

pub fn recompute_protocol_stats_chunk(
    env: &Env,
    start_id: u64,
    batch_size: u32,
) -> Result<(ProtocolStats, u64, bool), WillError> {
    let chunk = recompute_protocol_stats_chunk_snapshot(env, start_id, batch_size)?;
    Ok((chunk.stats, chunk.next_id, chunk.is_complete))
}

/// Recomputes protocol statistics from scratch by walking every will id ever
/// allocated (`1..=NextWillId`) and summing live wills.
///
/// # Transaction limit constraints & Off-chain simulation only
///
/// Each will ID check requires a persistent storage read (`DataKey::Will(id)`).
/// Soroban enforces a strict ceiling on transaction ledger read entries (40 entries)
/// and CPU instructions. Calling this function in an on-chain transaction when `NextWillId`
/// exceeds several dozen wills is guaranteed to fail due to footprint budget exhaustion.
///
/// This function is explicitly scoped to **off-chain simulation** (e.g. via RPC `simulateTransaction`)
/// or local audit helpers. For on-chain execution, use [`recompute_protocol_stats_chunk`] to paginate
/// through the ID space within the per-transaction budget.
pub fn recompute_protocol_stats(env: &Env) -> Result<ProtocolStats, WillError> {
    let last_id: u64 = env
        .storage()
        .instance()
        .get(&DataKey::NextWillId)
        .unwrap_or(0);

    let mut active_will_count: u64 = 0;
    let mut totals: Map<Address, i128> = Map::new(env);
    let mut id = 1u64;
    while id <= last_id {
        if let Some(will) = decode_will_entry(env, id) {
            if is_live_status(will.status) {
                active_will_count += 1;
                for (token, amount) in will.balances.iter() {
                    let prev = totals.get(token.clone()).unwrap_or(0);
                    let next = checked_add_balance(prev, amount)?;
                    totals.set(token, next);
                }
            }
        }
        id += 1;
    }

    // Preserve the token order of the stored stats so the result can be
    // compared field-for-field; tokens that are no longer locked anywhere are
    // reported with a zero total rather than dropped.
    let stored = get_protocol_stats(env);
    let mut total_locked_by_token = Vec::new(env);
    for entry in stored.total_locked_by_token.iter() {
        let total = totals.get(entry.token.clone()).unwrap_or(0);
        totals.remove(entry.token.clone());
        total_locked_by_token.push_back(TokenLockedBalance {
            token: entry.token,
            total_locked: total,
        });
    }
    for (token, total) in totals.iter() {
        total_locked_by_token.push_back(TokenLockedBalance {
            token,
            total_locked: total,
        });
    }

    Ok(ProtocolStats {
        active_will_count,
        total_locked_by_token,
    })
}

/// Compares stored protocol stats against a fresh full-scan recomputation,
/// returning `(consistent, discrepancies, computed_active_count)` without
/// ever holding a complete second copy of `ProtocolStats` in memory (#76).
///
/// `discrepancies` contains only the [`TokenLockedBalance`] entries where the
/// stored and computed totals differ (including tokens present in one side but
/// not the other). When the stats are consistent the list is empty, so the
/// caller can return a lightweight `ProtocolStatsAudit` regardless of how many
/// tokens the protocol tracks.
///
/// This is the building block for `audit_protocol_stats`; for a full copy of
/// the recomputed stats use `recompute_protocol_stats` or the chunked variant.
pub fn compare_protocol_stats(
    env: &Env,
    stored: &ProtocolStats,
) -> Result<(bool, Vec<TokenLockedBalance>, u64), WillError> {
    let last_id: u64 = env
        .storage()
        .instance()
        .get(&DataKey::NextWillId)
        .unwrap_or(0);

    let mut computed_active: u64 = 0;
    // Accumulate computed totals into a Map; we compare against stored
    // token-by-token after the scan without keeping a full ProtocolStats copy.
    let mut computed_totals: Map<Address, i128> = Map::new(env);
    let mut id = 1u64;
    while id <= last_id {
        if let Some(will) = decode_will_entry(env, id) {
            if is_live_status(will.status) {
                computed_active += 1;
                for (token, amount) in will.balances.iter() {
                    let prev = computed_totals.get(token.clone()).unwrap_or(0);
                    let next = checked_add_balance(prev, amount)?;
                    computed_totals.set(token, next);
                }
            }
        }
        id += 1;
    }

    let mut discrepancies: Vec<TokenLockedBalance> = Vec::new(env);
    let mut consistent = computed_active == stored.active_will_count;

    // Check every token in stored against computed.
    for entry in stored.total_locked_by_token.iter() {
        let computed_total = computed_totals.get(entry.token.clone()).unwrap_or(0);
        computed_totals.remove(entry.token.clone());
        if computed_total != entry.total_locked {
            consistent = false;
            discrepancies.push_back(TokenLockedBalance {
                token: entry.token,
                total_locked: computed_total,
            });
        }
    }
    // Any token in computed but not in stored is also a discrepancy.
    for (token, total) in computed_totals.iter() {
        if total != 0 {
            consistent = false;
            discrepancies.push_back(TokenLockedBalance {
                token,
                total_locked: total,
            });
        }
    }

    Ok((consistent, discrepancies, computed_active))
}

/// Persists a will's state, refreshing its storage TTL unless the will has
/// reached a terminal state.
///
/// `Released` and `Cancelled` are terminal: every entry point that could touch
/// a will again first asserts it is `Active` or `Triggered`, so nothing can
/// ever mutate one. Extending the TTL of a terminal will buys 60 more days of
/// rent for an entry that only `get_will` can read, at a price proportional to
/// its size. The entry is still written — readers keep seeing the final state
/// for the remainder of the TTL bought by the will's last active operation —
/// it just stops being renewed.
pub fn save_will(env: &Env, will: &Will) {
    let key = DataKey::Will(will.id);
    if let Some(previous) = decode_will_entry(env, will.id) {
        for guardian in previous.guardians.iter() {
            let address = guardian.address.clone();
            let mut still_guardian = false;
            for current in will.guardians.iter() {
                if current.address == address {
                    still_guardian = true;
                    break;
                }
            }
            if !still_guardian {
                env.storage()
                    .persistent()
                    .remove(&DataKey::GuardianVote(will.id, address.clone()));
                env.storage()
                    .persistent()
                    .remove(&DataKey::GuardianCancelVote(will.id, address));
            }
        }
    }
    env.storage().persistent().set(&key, will);
    bump_stats_epoch(env);
    if !matches!(will.status, WillStatus::Released | WillStatus::Cancelled) {
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
        // Keep the retained audit trail and its sequence counter alive
        // alongside the live will (#244). Settings and guardian-consent
        // changes save the will without appending history, so without this
        // the trail could lapse while the will itself stays usable.
        refresh_history_ttl(env, will.id);
    }
}

/// Refreshes the TTL of a will's retained `WillHistory` trail and its
/// `WillHistorySeq` counter together, if they exist (#244).
///
/// This is the single retention policy for the audit trail of a live will:
/// both keys are extended to the same [`BUMP_AMOUNT`] horizon whenever the
/// will itself is refreshed, so a long-lived estate never needs a separate
/// restoration step before its history is readable or its next append is
/// usable. Missing keys are left alone — there is nothing to retain, and
/// creating them here would fabricate state.
///
/// Terminal wills are not refreshed: [`save_will`] skips this for `Released`
/// and `Cancelled`, and [`archive_will`] removes both keys outright.
pub fn refresh_history_ttl(env: &Env, will_id: u64) {
    let history_key = DataKey::WillHistory(will_id);
    if env.storage().persistent().has(&history_key) {
        env.storage()
            .persistent()
            .extend_ttl(&history_key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
    let seq_key = DataKey::WillHistorySeq(will_id);
    if env.storage().persistent().has(&seq_key) {
        env.storage()
            .persistent()
            .extend_ttl(&seq_key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
}

/// Extends the persistent storage TTL of a live will record without modifying
/// its contents.
///
/// # Rent policy for Released wills with outstanding hashed claims
///
/// [`save_will`] deliberately stops renewing the TTL of terminal wills
/// (`Released` / `Cancelled`) so fully discharged records age out and are
/// collected by Soroban's state archival system. A `Released` will that still
/// carries unpaid hashed reserves in `Will::balances`, however, must remain
/// loadable until every beneficiary has claimed: `reveal_and_claim` reads the
/// record and writes the remaining balances back, and a TTL lapse in between
/// would force a restore of the entry before the next claim could succeed.
///
/// This helper is the explicit, narrowly scoped keepalive for exactly that
/// case. It only ever extends an existing `DataKey::Will(will_id)` entry — it
/// never creates, mutates, or re-validates the will, so entitlements are
/// untouched — and it is a no-op returning [`WillError::WillNotFound`] when the
/// record is absent (never created, explicitly archived, or already collected).
/// Callers are responsible for only invoking it while real outstanding claims
/// remain; once a record is fully discharged it must be left to expire under
/// the normal terminal rent behaviour.
pub fn extend_will_ttl(env: &Env, will_id: u64) -> Result<(), WillError> {
    let key = DataKey::Will(will_id);
    if !env.storage().persistent().has(&key) {
        return Err(WillError::WillNotFound);
    }
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    Ok(())
}

/// Loads a will by id, returning `WillError::WillNotFound` if it does not exist.
///
/// # Archived-entry limitation (issue #166)
///
/// Soroban's persistent-storage API does not expose *why* a key is absent.
/// This function therefore maps every `None` result to
/// [`WillError::WillNotFound`], which conflates three materially different
/// situations:
///
/// 1. **Never created** — the id was never allocated by `create_will`.
/// 2. **Explicitly archived** — the will reached a terminal state and was
///    moved to the `ArchivedWill` namespace by [`archive_will`].
/// 3. **TTL-archived by the network** — the will's persistent entry lapsed
///    (terminal wills no longer renew their TTL, see [`save_will`]) and was
///    archived by Soroban once its TTL hit zero.
///
/// With soroban-sdk 22 there is **no API to distinguish an archived-but-
/// existing entry from a truly absent one**: `has`/`get` treat archived keys
/// as missing (in the test host they surface a testing-only diagnostic; on
/// the live network an invocation that touches an archived entry fails at the
/// host level before contract code runs). Callers — including the SDK and app,
/// which treat [`WillError::WillNotFound`] as "no such will" — cannot tell a
/// genuinely nonexistent will apart from one that exists on-chain but needs to
/// be restored, and a will that was explicitly archived cannot be located via
/// this function at all.
///
/// A dedicated `WillArchived` error code is deferred to a follow-up: it is
/// not implementable with the current SDK version, so this documentation is
/// the contract's contract with its consumers until the storage API grows an
/// archived-entry probe.
///
/// # Schema versioning (issue #446)
///
/// The entry is read as a raw `Val` and decoded through
/// [`migration::decode_will`], so wills written with an older `Will` layout
/// still load after a field is added. A will that matches no known layout
/// yields [`WillError::UnsupportedSchemaVersion`].
pub fn load_will(env: &Env, will_id: u64) -> Result<Will, WillError> {
    let key = DataKey::Will(will_id);
    let raw: Val = env
        .storage()
        .persistent()
        .get(&key)
        .ok_or(WillError::WillNotFound)?;
    migration::decode_will(env, &raw)
}

/// Per-ID diagnostic read of a will entry, for batch callers that must tell
/// an absent id apart from a present-but-incompatible one (#240).
///
/// Unlike the permissive batch lookup that silently skips every load error,
/// this surfaces the distinction explicitly:
///
/// - [`WillError::WillNotFound`] — the id was never created, was explicitly
///   archived, or its entry was TTL-archived by the network (see
///   [`load_will`] for why these cannot be told apart).
/// - [`WillError::UnsupportedSchemaVersion`] — the entry exists but matches no
///   known layout, so it needs migration rather than being reported absent.
///
/// No other data is exposed: the error carries only the declared error code.
pub fn load_will_diagnostic(env: &Env, will_id: u64) -> Result<Will, WillError> {
    load_will(env, will_id)
}

/// Adds `will_id` to the index list stored at `key`, if not already present.
///
/// Enforces [`MAX_WILLS_PER_INDEX`]: if the list is already at the cap and
/// `will_id` is not already in it, this panics with [`WillError::TooManyWills`]
/// before any write happens. This prevents the serialised `Vec<u64>` from
/// growing large enough to hit Soroban's per-entry size ceiling, which would
/// cause a mid-`create_will` failure after the token transfer has already
/// succeeded.
///
/// The write and the TTL bump are skipped when the id is already indexed: the
/// resulting entry would be byte-for-byte identical, so paying to store it
/// again buys nothing.
fn index_push(env: &Env, key: DataKey, will_id: u64) {
    let mut ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    if !ids.contains(will_id) {
        if ids.len() >= MAX_WILLS_PER_INDEX {
            panic_with_error!(env, WillError::TooManyWills);
        }
        ids.push_back(will_id);
        env.storage().persistent().set(&key, &ids);
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
}

/// Checks, without writing anything, that indexing a brand-new will for
/// `owner` and each of `beneficiaries` would not exceed
/// [`MAX_WILLS_PER_INDEX`] for any of them.
///
/// A newly allocated will id can never already be present in an existing
/// index, so this only needs to check each index's current length against
/// the cap -- unlike [`index_push`], it never needs the will id itself.
///
/// Called by `create_will` before any token transfer, so a call that was
/// always going to fail this cap does so on the cheap in-contract check
/// rather than after the transfer already succeeded (#260).
pub fn assert_index_capacity(env: &Env, owner: &Address, beneficiaries: &Vec<Beneficiary>) {
    assert_single_index_capacity(env, &DataKey::OwnerWills(owner.clone()));
    for beneficiary in beneficiaries.iter() {
        // Lazily trim stale terminal will IDs from the beneficiary's reverse
        // index before checking capacity (#75). A will whose storage entry has
        // been TTL-archived by the network (or reached a terminal status and
        // was never explicitly archived) leaves its ID in the beneficiary's
        // index indefinitely. Without trimming, a beneficiary on enough
        // historical wills permanently exhausts `MAX_WILLS_PER_INDEX` even
        // though they hold no live claims.
        trim_stale_beneficiary_index(env, &beneficiary.address);
        assert_single_index_capacity(env, &DataKey::BeneficiaryWills(beneficiary.address.clone()));
    }
}

/// Removes IDs of wills that are no longer live from the `BeneficiaryWills`
/// index for `beneficiary`.
///
/// A will ID is considered stale if its persistent-storage entry is absent
/// (TTL-archived by the network) or its status is a terminal state
/// (`Released`, `Cancelled`, or `Settled`). Stale IDs count toward
/// `MAX_WILLS_PER_INDEX` and permanently block the beneficiary from being
/// named on new wills once the cap is reached (#75). By purging them here,
/// before the capacity check in `assert_index_capacity`, we reclaim index
/// slots that the normal release/cancel/archive paths should have freed.
///
/// This is a **write**: when stale IDs are found the trimmed list is written
/// back to persistent storage. It is called only from `assert_index_capacity`,
/// which runs inside `create_will` before the token transfer, so the write is
/// safe even in that context.
fn trim_stale_beneficiary_index(env: &Env, beneficiary: &Address) {
    let key = DataKey::BeneficiaryWills(beneficiary.clone());
    let ids: Vec<u64> = match env.storage().persistent().get(&key) {
        Some(v) => v,
        None => return,
    };

    let mut live_ids: Vec<u64> = Vec::new(env);
    let mut found_stale = false;

    for id in ids.iter() {
        let is_live = match decode_will_entry(env, id) {
            // Will entry is present: keep it only if it is in a non-terminal
            // (live) state.
            Some(will) => is_live_status(will.status),
            // Will entry is absent: either TTL-archived by the network or
            // explicitly archived via `archive_will`. Either way, stale.
            None => false,
        };
        if is_live {
            live_ids.push_back(id);
        } else {
            found_stale = true;
        }
    }

    if found_stale {
        env.storage().persistent().set(&key, &live_ids);
        if !live_ids.is_empty() {
            env.storage()
                .persistent()
                .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
        }
    }
}

fn assert_single_index_capacity(env: &Env, key: &DataKey) {
    let ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(key)
        .unwrap_or_else(|| Vec::new(env));
    if ids.len() >= MAX_WILLS_PER_INDEX {
        panic_with_error!(env, WillError::TooManyWills);
    }
}

/// Maximum number of portfolio-migration discovery aliases followed by
/// [`discovery_owner`] (#460). Sized well above typical migration chains
/// while still bounding storage reads, with cycle detection preventing loops.
pub const MAX_DISCOVERY_ALIAS_HOPS: u32 = 32;

/// Follows the portfolio-migration discovery aliases for `owner` (#207, #460).
///
/// `migrate_owner_portfolio` moves the index entries to a new discovery
/// address but deliberately leaves `Will.owner` unchanged (it remains the
/// authorization/refund owner). Lifecycle writes therefore still arrive with
/// the original owner, and must be redirected here so the destination
/// portfolio stays coherent. The hop limit bounds the work and explicit
/// cycle tracking stops alias loops.
pub fn discovery_owner(env: &Env, owner: &Address) -> Address {
    let mut current = owner.clone();
    let mut visited = Vec::new(env);
    visited.push_back(current.clone());
    for _ in 0..MAX_DISCOVERY_ALIAS_HOPS {
        let next: Option<Address> = env
            .storage()
            .persistent()
            .get(&DataKey::OwnerDiscoveryAlias(current.clone()));
        match next {
            Some(next) if next != current && !visited.contains(&next) => {
                visited.push_back(next.clone());
                current = next;
            }
            _ => break,
        }
    }
    current
}

/// Adds `will_id` to the index of wills owned by `owner`, if not already present.
pub fn index_by_owner(env: &Env, owner: &Address, will_id: u64) {
    let owner = discovery_owner(env, owner);
    index_push(env, DataKey::OwnerWills(owner), will_id);
}

/// Extends the TTL of the `OwnerWills` index for `owner` without modifying
/// its content, if the entry is present.
///
/// Called by `check_in` and `trigger_will` so that an owner who holds wills
/// for longer than `BUMP_AMOUNT` ledgers without creating or removing any
/// will never finds their `OwnerWills` entry silently expired. Without this
/// refresh, `index_push` in a subsequent `create_will` would see a missing
/// key, initialise a fresh `Vec::new(env)`, and strand all previously
/// indexed will ids in an unreachable state (issue #41).
///
/// The TTL bump is applied only when the entry already exists: a missing entry
/// means the owner has no indexed wills, so there is nothing to protect.
pub fn refresh_owner_index_ttl(env: &Env, owner: &Address) {
    let key = DataKey::OwnerWills(owner.clone());
    if env.storage().persistent().has(&key) {
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
}

/// Adds `will_id` to the index of wills `beneficiary` is named in, if not already present.
pub fn index_by_beneficiary(env: &Env, beneficiary: &Address, will_id: u64) {
    index_push(env, DataKey::BeneficiaryWills(beneficiary.clone()), will_id);
}

/// Removes `will_id` from the index of wills `beneficiary` is named in.
///
/// Used by `update_beneficiaries` to keep the reverse index accurate when a
/// beneficiary is dropped from a will. Returns without writing when the id is
/// not in the list, so an address that was never indexed costs a read instead
/// of a read plus a pointless rewrite.
///
/// Uses order-preserving removal to maintain the monotonic ordering invariant
/// that `paginate_ids` depends on.
///
/// The TTL is refreshed after every write so that an index entry that is only
/// ever pruned (never freshly added to) does not expire before the underlying
/// wills do.
pub fn remove_beneficiary_index(env: &Env, beneficiary: &Address, will_id: u64) {
    let key = DataKey::BeneficiaryWills(beneficiary.clone());
    let Some(ids) = env.storage().persistent().get::<_, Vec<u64>>(&key) else {
        return;
    };
    let Some(_index) = ids.first_index_of(will_id) else {
        return;
    };
    let mut new_ids = Vec::new(env);
    for id in ids.iter() {
        if id != will_id {
            new_ids.push_back(id);
        }
    }
    env.storage().persistent().set(&key, &new_ids);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

/// Removes `will_id` from the index of wills owned by `owner`.
///
/// Used by `distribute` and `cancel_will` to keep the owner index accurate
/// after a will reaches a terminal state. Returns without writing when the id
/// is not in the list.
///
/// Uses order-preserving removal to maintain the monotonic ordering invariant
/// that `paginate_ids` depends on.
pub fn remove_owner_index(env: &Env, owner: &Address, will_id: u64) {
    let owner = discovery_owner(env, owner);
    let key = DataKey::OwnerWills(owner);
    let Some(ids) = env.storage().persistent().get::<_, Vec<u64>>(&key) else {
        return;
    };
    let Some(_index) = ids.first_index_of(will_id) else {
        return;
    };
    let mut new_ids = Vec::new(env);
    for id in ids.iter() {
        if id != will_id {
            new_ids.push_back(id);
        }
    }
    env.storage().persistent().set(&key, &new_ids);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

/// Returns the list of will ids owned by `owner`.
///
/// Also refreshes the TTL of the `OwnerWills` entry when it exists, so that a
/// read-only query from the owner's dashboard counts as activity for the
/// purpose of keeping the index alive (issue #41).
pub fn get_owner_wills(env: &Env, owner: &Address) -> Vec<u64> {
    // Queries intentionally use the literal address: after migration the
    // old owner's portfolio is empty and the destination owns the entries.
    let key = DataKey::OwnerWills(owner.clone());
    let ids: Option<Vec<u64>> = env.storage().persistent().get(&key);
    if ids.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
    ids.unwrap_or_else(|| Vec::new(env))
}

/// Returns one bounded page of the will ids owned by `owner`, together with
/// the cursor to pass to the next call.
///
/// `cursor` is an exclusive will id (pass `None` or `0` for the first page);
/// `limit` is capped at [`MAX_PAGE_SIZE`]. The returned cursor is the last id
/// of the page when more ids may follow, and `None` once the index is
/// exhausted, so a caller can stop as soon as it sees `None`.
///
/// This is the building block for bounded owner-statistics accumulation: each
/// call loads at most `min(limit, MAX_PAGE_SIZE)` ids from the owner index,
/// independent of the total portfolio size. It relies on the same
/// **ORDERING INVARIANT** as [`paginate_ids`] — the index stays monotonically
/// ascending and removals are order-preserving — so paging never skips or
/// repeats an id.
pub fn get_owner_wills_page(
    env: &Env,
    owner: &Address,
    cursor: Option<u64>,
    limit: u32,
) -> (Vec<u64>, Option<u64>) {
    let ids = get_owner_wills(env, owner);
    let page = paginate_ids(env, &ids, cursor, limit);
    let next_cursor = match page.last() {
        // A short page means the index is exhausted; a full page may have
        // more ids after it.
        Some(last) if page.len() >= limit.min(MAX_PAGE_SIZE) => Some(last),
        _ => None,
    };
    (page, next_cursor)
}

// ── Per-owner, per-status index helpers (#77) ────────────────────────────────

/// Adds `will_id` to the per-owner, per-status index for `status`.
///
/// Called whenever a will first enters `status` (creation, trigger, emergency
/// check-in, etc.).  The list is capped at `MAX_WILLS_PER_INDEX` and writes
/// are skipped when the id is already present, matching the behaviour of the
/// shared `index_push` helper used by `OwnerWills`.
pub fn index_owner_status(env: &Env, owner: &Address, status: WillStatus, will_id: u64) {
    let owner = discovery_owner(env, owner);
    let key = DataKey::OwnerStatusWills(owner, status);
    let mut ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    if !ids.contains(will_id) {
        if ids.len() >= MAX_WILLS_PER_INDEX {
            // Silently drop rather than panic: the primary OwnerWills index
            // already enforces the cap before any will can be created, so
            // this path is unreachable in practice.  If it ever is reached,
            // failing here would block a status transition, which is worse
            // than a temporarily incomplete secondary index.
            return;
        }
        ids.push_back(will_id);
        env.storage().persistent().set(&key, &ids);
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
}

/// Removes `will_id` from the per-owner, per-status index for `status`.
///
/// Called whenever a will leaves `status` (transition to a new status,
/// removal from the owner index on cancellation/release, or archival).
/// Returns without writing when the id is absent.
pub fn remove_owner_status_index(env: &Env, owner: &Address, status: WillStatus, will_id: u64) {
    let owner = discovery_owner(env, owner);
    let key = DataKey::OwnerStatusWills(owner, status);
    let Some(ids) = env.storage().persistent().get::<_, Vec<u64>>(&key) else {
        return;
    };
    if ids.first_index_of(will_id).is_none() {
        return;
    }
    let mut new_ids = Vec::new(env);
    for id in ids.iter() {
        if id != will_id {
            new_ids.push_back(id);
        }
    }
    if new_ids.is_empty() {
        env.storage().persistent().remove(&key);
    } else {
        env.storage().persistent().set(&key, &new_ids);
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
}

/// Moves `will_id` from the `from` status bucket to the `to` status bucket
/// in the per-owner, per-status index.
///
/// This is the single call-site a status transition needs: it removes the id
/// from the old bucket and inserts it into the new one atomically (within the
/// same contract invocation).
pub fn transition_owner_status_index(
    env: &Env,
    owner: &Address,
    from: WillStatus,
    to: WillStatus,
    will_id: u64,
) {
    remove_owner_status_index(env, owner, from, will_id);
    index_owner_status(env, owner, to, will_id);
}

/// Returns the ids from the per-owner, per-status index for `status`, also
/// refreshing the TTL so a read-only query keeps the entry alive.
pub fn get_owner_status_wills(env: &Env, owner: &Address, status: WillStatus) -> Vec<u64> {
    // Literal address, matching `get_owner_wills` (issue #207).
    let key = DataKey::OwnerStatusWills(owner.clone(), status);
    let ids: Option<Vec<u64>> = env.storage().persistent().get(&key);
    if ids.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
    ids.unwrap_or_else(|| Vec::new(env))
}

/// Removes `will_id` from every per-owner, per-status bucket it might occupy.
///
/// Used by `archive_will` and any cleanup path that removes a will from the
/// owner index without knowing which status it was last in.
pub fn remove_owner_status_index_all(env: &Env, owner: &Address, will_id: u64) {
    for status in [
        WillStatus::PendingConfirmation,
        WillStatus::Active,
        WillStatus::Triggered,
        WillStatus::Released,
        WillStatus::Cancelled,
        WillStatus::Settled,
    ] {
        remove_owner_status_index(env, owner, status, will_id);
    }
}

/// Removes IDs of wills that are no longer live (or where `guardian` is no
/// longer assigned) from the `GuardianWills` index for `guardian` (#443).
fn trim_stale_guardian_index(env: &Env, guardian: &Address) {
    let key = DataKey::GuardianWills(guardian.clone());
    let ids: Vec<u64> = match env.storage().persistent().get(&key) {
        Some(v) => v,
        None => return,
    };

    let mut live_ids: Vec<u64> = Vec::new(env);
    let mut found_stale = false;

    for id in ids.iter() {
        let is_current = match decode_will_entry(env, id) {
            Some(will) => {
                is_live_status(will.status) && will.guardians.iter().any(|g| &g.address == guardian)
            }
            None => false,
        };
        if is_current {
            live_ids.push_back(id);
        } else {
            found_stale = true;
        }
    }

    if found_stale {
        if live_ids.is_empty() {
            env.storage().persistent().remove(&key);
        } else {
            env.storage().persistent().set(&key, &live_ids);
            env.storage()
                .persistent()
                .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
        }
    }
}

/// Checks, without writing new entries, that indexing a will for each
/// guardian address would not exceed [`MAX_WILLS_PER_INDEX`] (#443).
pub fn assert_guardian_index_capacity(env: &Env, guardians: &Vec<Address>) {
    for guardian in guardians.iter() {
        trim_stale_guardian_index(env, &guardian);
        assert_single_index_capacity(env, &DataKey::GuardianWills(guardian));
    }
}

/// Checks capacity for a slice/list of [`Guardian`] structs (#443).
pub fn assert_guardian_struct_index_capacity(env: &Env, guardians: &Vec<crate::types::Guardian>) {
    for guardian in guardians.iter() {
        trim_stale_guardian_index(env, &guardian.address);
        assert_single_index_capacity(env, &DataKey::GuardianWills(guardian.address.clone()));
    }
}

/// Adds `will_id` to the index of wills `guardian` is assigned to, if not
/// already present (#443).
pub fn index_by_guardian(env: &Env, guardian: &Address, will_id: u64) {
    index_push(env, DataKey::GuardianWills(guardian.clone()), will_id);
}

/// Removes `will_id` from the index of wills `guardian` is assigned to (#443).
pub fn remove_guardian_index(env: &Env, guardian: &Address, will_id: u64) {
    let key = DataKey::GuardianWills(guardian.clone());
    let Some(ids) = env.storage().persistent().get::<_, Vec<u64>>(&key) else {
        return;
    };
    if ids.first_index_of(will_id).is_none() {
        return;
    }
    let mut new_ids = Vec::new(env);
    for id in ids.iter() {
        if id != will_id {
            new_ids.push_back(id);
        }
    }
    if new_ids.is_empty() {
        env.storage().persistent().remove(&key);
    } else {
        env.storage().persistent().set(&key, &new_ids);
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
}

/// Returns the list of will ids `guardian` is currently assigned to, also
/// refreshing the TTL of the `GuardianWills` entry when present (#443).
pub fn get_guardian_wills(env: &Env, guardian: &Address) -> Vec<u64> {
    let key = DataKey::GuardianWills(guardian.clone());
    let ids: Option<Vec<u64>> = env.storage().persistent().get(&key);
    if ids.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
    ids.unwrap_or_else(|| Vec::new(env))
}

/// Returns the list of will ids `beneficiary` is named in.
pub fn get_beneficiary_wills(env: &Env, beneficiary: &Address) -> Vec<u64> {
    let key = DataKey::BeneficiaryWills(beneficiary.clone());
    env.storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env))
}

/// Returns the number of will ids currently indexed for `beneficiary` (#470).
///
/// Reads `BeneficiaryWills` and returns its length without returning the ID
/// vector to the caller, extending the entry's TTL when present.
pub fn get_beneficiary_wills_count(env: &Env, beneficiary: &Address) -> u32 {
    let key = DataKey::BeneficiaryWills(beneficiary.clone());
    let ids: Option<Vec<u64>> = env.storage().persistent().get(&key);
    if let Some(ids) = ids {
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
        ids.len()
    } else {
        0
    }
}

/// Adds `will_id` to the global index of Triggered wills, if not already present.
///
/// ## Why this index is bounded
///
/// Unlike the per-address `OwnerWills` / `BeneficiaryWills` indexes, this one
/// is shared by the whole protocol, so a hard [`MAX_WILLS_PER_INDEX`] cap
/// would be actively harmful here: any single address triggering a will could
/// push the *global* index to the cap and make `trigger_will` fail for
/// everyone (#368). The size is instead kept down by construction:
///
/// 1. **Entries only exist while a will is `Triggered`.** Every path that
///    moves a will out of `Triggered` — `emergency_checkin`,
///    `guardian_cancel_trigger`, `release_inheritance`, `guardian_trigger`,
///    `cancel_will`, and `archive_will` — calls [`unindex_triggered_will`]
///    first, so the index tracks the live trigger set rather than a
///    cumulative history.
/// 2. **Wills are removed from it on every other terminal transition too**
///    (see `storage::archive_will`), so a will that is settled and archived
///    leaves nothing behind.
/// 3. **A will is indexed at most once per trigger cycle**, and a cycle ends
///    with the will leaving `Triggered`, so the index cannot accumulate
///    duplicates or repeats.
///
/// In the steady state the index therefore holds one id per will that is
/// concurrently inside its grace period, which is bounded by how many wills
/// are live at once rather than by total history.
///
/// Reads are still bounded per call: [`get_triggered_wills_page`] pages the
/// vector with [`paginate_ids`] so a keeper bot never has to deserialise the
/// whole index. That is why no cap is applied on the write path.
pub fn index_triggered_will(env: &Env, will_id: u64) {
    let key = DataKey::TriggeredWills;
    let mut ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    if !ids.contains(will_id) {
        ids.push_back(will_id);
        env.storage().persistent().set(&key, &ids);
        env.storage()
            .persistent()
            .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    }
}

/// Removes `will_id` from the global index of Triggered wills.
///
/// Called when a will transitions *away* from `Triggered` (e.g. via
/// `emergency_checkin` or `release_inheritance`). Returns without writing
/// when the id is not in the list, so the common case costs a read instead
/// of a read plus a rewrite.
///
/// Refreshes the TTL after a successful write, matching
/// [`index_triggered_will`] and the other removal helpers (`#69`). Without
/// it, a period in which *only* Triggered wills leave the index never renews
/// the `TriggeredWills` entry, so an index that is exclusively pruned — the
/// steady state of a long-running protocol — would slowly walk its TTL down
/// to zero and take the remaining still-Triggered ids with it.
pub fn unindex_triggered_will(env: &Env, will_id: u64) {
    let key = DataKey::TriggeredWills;
    let Some(mut ids) = env.storage().persistent().get::<_, Vec<u64>>(&key) else {
        return;
    };
    let Some(index) = ids.first_index_of(will_id) else {
        return;
    };
    ids.remove_unchecked(index);
    env.storage().persistent().set(&key, &ids);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

/// Returns the full list of will ids currently in `Triggered` status.
///
/// Internal-only helper: it deserialises the entire index. The public
/// entry point is [`get_triggered_wills_page`], which bounds the read.
pub fn get_triggered_wills(env: &Env) -> Vec<u64> {
    let key = DataKey::TriggeredWills;
    env.storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env))
}

/// Returns one page of the `Triggered` index, for `get_triggered_wills`.
///
/// Delegates to [`paginate_ids`], so `cursor` is an exclusive will id (pass
/// `None` or `0` for the first page) and `limit` is capped at
/// [`MAX_PAGE_SIZE`]. Callers page until a returned page is shorter than the
/// limit, or empty, to know they have seen the whole index.
///
/// This relies on the same **ORDERING INVARIANT** as every other paginated
/// index: the vector must stay monotonically ascending, and
/// [`unindex_triggered_will`] must keep using order-preserving removal (it
/// does — `remove_unchecked`, not swap-with-last), so removing a triggered id
/// in the middle never causes a later id to be skipped or repeated across
/// pages. Ids are appended in allocation order and never rewritten, so the
/// vector is ascending by construction.
pub fn get_triggered_wills_page(env: &Env, cursor: Option<u64>, limit: u32) -> Vec<u64> {
    let ids = get_triggered_wills(env);
    paginate_ids(env, &ids, cursor, limit)
}

/// Returns the full vote record for `guardian` in the current trigger cycle
/// for `will_id`, or `None` if they have not voted.
pub fn get_guardian_vote(
    env: &Env,
    will_id: u64,
    guardian: &Address,
) -> Option<GuardianVoteRecord> {
    let key = DataKey::GuardianVote(will_id, guardian.clone());
    env.storage().persistent().get(&key)
}

/// Returns whether a vote recorded at `vote_timestamp` is still inside its
/// `expiry_days` window at `now`, i.e. whether it has not expired yet.
///
/// This is the single expiry rule shared by every guardian-vote reader:
/// [`has_guardian_voted`], [`has_guardian_cancel_voted`] and
/// `WillContract::get_guardian_vote_status`. Keeping one implementation means
/// a fix (or a mistake) in the expiry arithmetic can no longer land in one
/// call site and miss another (#359).
///
/// The elapsed-time subtraction is **saturating**. If `now` is earlier than
/// the recorded timestamp — clock skew, a rewound test ledger, or repaired /
/// corrupted state — the elapsed time is treated as zero and the record is
/// live, rather than underflowing and panicking the transaction.
pub fn vote_is_live(now: u64, vote_timestamp: u64, expiry_days: u64) -> bool {
    now.saturating_sub(vote_timestamp) <= expiry_days.saturating_mul(SECONDS_PER_DAY)
}

/// Returns whether `guardian` has a non-expired vote in the current trigger
/// cycle for `will_id`. A vote is considered expired if `now - vote_timestamp`
/// exceeds `expiry_days * SECONDS_PER_DAY` (see [`vote_is_live`]).
///
/// A record timestamped *after* `now` is reported as **not voted** here, even
/// though [`vote_is_live`] treats such a record as live: these helpers feed
/// the quorum counters, and a quorum must never be reachable from a vote that
/// has not been cast yet. The read-only `get_guardian_vote_status` query
/// reports the stored record instead (#359).
pub fn has_guardian_voted(
    env: &Env,
    will_id: u64,
    guardian: &Address,
    now: u64,
    expiry_days: u64,
) -> bool {
    if let Some(record) = get_guardian_vote(env, will_id, guardian) {
        now >= record.timestamp && vote_is_live(now, record.timestamp, expiry_days)
    } else {
        false
    }
}

/// Records that `guardian` has voted in the current trigger cycle for `will_id`,
/// storing the vote timestamp and reason code.
pub fn set_guardian_voted(
    env: &Env,
    will_id: u64,
    guardian: &Address,
    timestamp: u64,
    reason: GuardianVoteReason,
) {
    let key = DataKey::GuardianVote(will_id, guardian.clone());
    let record = GuardianVoteRecord { timestamp, reason };
    env.storage().persistent().set(&key, &record);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

/// Removes the trigger vote recorded for `guardian` against `will_id`, if any.
///
/// Used by `reject_guardian_role` so a guardian who withdraws consent after
/// voting stops contributing weight to the current cycle (#374).
pub fn clear_guardian_vote(env: &Env, will_id: u64, guardian: &Address) {
    let key = DataKey::GuardianVote(will_id, guardian.clone());
    env.storage().persistent().remove(&key);
}

/// Removes the cancel-trigger vote recorded for `guardian`, if any.
///
/// Counterpart to [`clear_guardian_vote`] for the cancel cycle (#374).
pub fn clear_guardian_cancel_vote(env: &Env, will_id: u64, guardian: &Address) {
    let key = DataKey::GuardianCancelVote(will_id, guardian.clone());
    env.storage().persistent().remove(&key);
}

/// Clears all guardian votes cast against `will`, starting a fresh voting cycle.
///
/// Called whenever a will returns to `Active` (e.g. via `emergency_checkin`)
/// so that guardians can vote again in a subsequent incapacitation event.
///
/// `will.guardian_votes` holds the live tally from [`tally_guardian_votes`],
/// so a zero count means no *unexpired* `GuardianVote` entry exists and the
/// removals — up to [`crate::MAX_GUARDIANS`] of them — can be skipped. Any
/// expired record left behind is inert: it never counts toward a tally and is
/// overwritten if that guardian votes again. This is the common case: most
/// wills never see a guardian vote at all.
pub fn reset_guardian_votes(env: &Env, will: &Will) {
    if will.guardian_votes == 0 {
        return;
    }
    for guardian in will.guardians.iter() {
        let key = DataKey::GuardianVote(will.id, guardian.address.clone());
        env.storage().persistent().remove(&key);
    }
}

/// Returns the timestamp of `guardian`'s cancel-trigger vote for `will_id`
/// when that vote is still live at `now`, or `None` otherwise.
///
/// This is the read-only counterpart of [`has_guardian_cancel_voted`] and
/// uses exactly the same liveness rule: the record must exist, must not be
/// timestamped after `now`, and must satisfy [`vote_is_live`]. It therefore
/// agrees with [`recount_guardian_cancel_votes`] about which votes count
/// toward the cancel quorum, while additionally reporting *when* the vote was
/// cast so recovery dashboards can show its remaining validity (#214).
///
/// Unlike the recount helpers this never mutates storage: an expired record is
/// reported as `None` but left in place for the next recount pass to drop.
pub fn get_guardian_cancel_vote(
    env: &Env,
    will_id: u64,
    guardian: &Address,
    now: u64,
    expiry_days: u64,
) -> Option<u64> {
    let key = DataKey::GuardianCancelVote(will_id, guardian.clone());
    let record = env
        .storage()
        .persistent()
        .get::<_, GuardianVoteRecord>(&key)?;
    if now >= record.timestamp && vote_is_live(now, record.timestamp, expiry_days) {
        Some(record.timestamp)
    } else {
        None
    }
}

/// Returns whether `guardian` has a non-expired cancel vote in the current
/// cycle for `will_id`.
///
/// Expiry is decided by [`vote_is_live`], the same rule `has_guardian_voted`
/// uses, and a record timestamped after `now` is likewise reported as not
/// voted so it cannot contribute weight to a cancel quorum (#359).
pub fn has_guardian_cancel_voted(
    env: &Env,
    will_id: u64,
    guardian: &Address,
    now: u64,
    expiry_days: u64,
) -> bool {
    let key = DataKey::GuardianCancelVote(will_id, guardian.clone());
    if let Some(record) = env
        .storage()
        .persistent()
        .get::<_, GuardianVoteRecord>(&key)
    {
        now >= record.timestamp && vote_is_live(now, record.timestamp, expiry_days)
    } else {
        false
    }
}

/// Records that `guardian` has cast a cancel-trigger vote for `will_id`.
pub fn set_guardian_cancel_voted(env: &Env, will_id: u64, guardian: &Address, timestamp: u64) {
    let key = DataKey::GuardianCancelVote(will_id, guardian.clone());
    let record = GuardianVoteRecord {
        timestamp,
        reason: GuardianVoteReason::Other,
    };
    env.storage().persistent().set(&key, &record);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

/// Recomputes the release-vote tallies for `will` from the vote records that
/// are still live at `now`, deleting the expired ones on the way through.
///
/// [`has_guardian_voted`] treats a record older than `expiry_days` as absent,
/// but it leaves the record (and the will's persisted
/// `guardian_vote_weight` / `guardian_votes` counters) untouched. A guardian
/// could therefore vote once per expiry window and have every one of those
/// votes added on top of the previous one, reaching `guardian_threshold` alone
/// (#372). Recomputing from the live records keeps the counters and the
/// expiry rule in agreement: an expired vote contributes nothing.
///
/// Only the current guardian list is inspected — at most [`crate::MAX_GUARDIANS`]
/// keys, the same bound [`reset_guardian_votes`] walks — so this is cheap
/// enough to run on every vote.
///
/// Returns the live `(weight, votes)` tallies.
pub fn recount_guardian_votes(env: &Env, will: &Will, now: u64, expiry_days: u64) -> (u32, u32) {
    let mut weight: u32 = 0;
    let mut votes: u32 = 0;
    for guardian in will.guardians.iter() {
        let key = DataKey::GuardianVote(will.id, guardian.address.clone());
        if env
            .storage()
            .persistent()
            .get::<_, GuardianVoteRecord>(&key)
            .is_none()
        {
            continue;
        }
        if has_guardian_voted(env, will.id, &guardian.address, now, expiry_days) {
            if guardian.consent == crate::GuardianConsent::Accepted {
                weight = weight.saturating_add(guardian.weight);
                votes = votes.saturating_add(1);
            }
        } else {
            // Expired: drop the row so it cannot be recounted on a later pass.
            env.storage().persistent().remove(&key);
        }
    }
    (weight, votes)
}

/// Recomputes the cancel-vote tallies for `will` from the cancel-vote records
/// that are still live at `now`, deleting the expired ones on the way through.
///
/// The cancel-vote counterpart of [`recount_guardian_votes`], with the same
/// rationale: a cancel quorum must not be reachable by one guardian voting
/// repeatedly across successive expiry windows (#372).
///
/// Returns the live `(weight, votes)` tallies.
pub fn recount_guardian_cancel_votes(
    env: &Env,
    will: &Will,
    now: u64,
    expiry_days: u64,
) -> (u32, u32) {
    let mut weight: u32 = 0;
    let mut votes: u32 = 0;
    for guardian in will.guardians.iter() {
        let key = DataKey::GuardianCancelVote(will.id, guardian.address.clone());
        if env
            .storage()
            .persistent()
            .get::<_, GuardianVoteRecord>(&key)
            .is_none()
        {
            continue;
        }
        if has_guardian_cancel_voted(env, will.id, &guardian.address, now, expiry_days) {
            if guardian.consent == crate::GuardianConsent::Accepted {
                weight = weight.saturating_add(guardian.weight);
                votes = votes.saturating_add(1);
            }
        } else {
            env.storage().persistent().remove(&key);
        }
    }
    (weight, votes)
}

/// Clears all guardian cancel-trigger votes for `will`, starting a fresh cycle.
///
/// Called when a cancel-trigger vote reaches quorum (returning the will to
/// `Active`) so the cancel-vote counters are clean for any future triggered state.
/// Skipped when `guardian_cancel_votes == 0` to avoid unnecessary storage reads.
pub fn reset_guardian_cancel_votes(env: &Env, will: &Will) {
    if will.guardian_cancel_votes == 0 {
        return;
    }
    for guardian in will.guardians.iter() {
        let key = DataKey::GuardianCancelVote(will.id, guardian.address.clone());
        env.storage().persistent().remove(&key);
    }
}

// ── Paginated index lookups ──────────────────────────────────────────────

/// Returns a bounded page of will ids from a `Vec<u64>` index.
///
/// If `cursor` is `Some(id)`, results start *after* that id (exclusive).
/// `limit` is capped at [`MAX_PAGE_SIZE`].
///
/// **ORDERING INVARIANT**: This function assumes the index vector stays
/// monotonically ordered (ascending). If entries are removed via
/// `remove_beneficiary_index` or `remove_owner_index`, they MUST use
/// order-preserving removal. Non-order-preserving removal (e.g. swap-with-last)
/// breaks the cursor contract, causing entries to be permanently skipped or
/// duplicated across pages.
pub fn paginate_ids(env: &Env, ids: &Vec<u64>, cursor: Option<u64>, limit: u32) -> Vec<u64> {
    let page_size = limit.min(MAX_PAGE_SIZE);
    let mut result = Vec::new(env);
    if page_size == 0 {
        return result;
    }

    // Cursor semantics (#492): the cursor is a *value bound* ("ids strictly
    // greater than this"), never a position in the vector, so a cursor from
    // a stale query stays well-defined:
    // - if the cursor's own will was removed since the previous page, paging
    //   resumes right after where it used to be: nothing is skipped and
    //   nothing is repeated;
    // - wills added since the previous page get higher ids and appear on a
    //   later page;
    // - a cursor at or beyond the largest indexed id (out of bounds), or any
    //   cursor on an empty index, yields an empty page.
    // Every id is compared against the cursor (not just the leading run), so
    // a page can never contain an id at or below the cursor.
    if let Some(cursor_val) = cursor {
        // The index is ascending, so its last entry is the largest id.
        // Short-circuit: if the cursor is at-or-beyond the last id in the
        // index, no entry can satisfy `id > cursor_val`, so return empty
        // without iterating at all.
        match ids.last() {
            Some(last) if cursor_val < last => {}
            _ => return result,
        }
    }

    // Use a separate counter so we avoid calling `result.len()` (a Soroban
    // `Vec` operation) on every iteration, and hoist the cursor branch out
    // of the hot path with two separate loops — one for the cursor case and
    // one for the full-scan case. This eliminates the repeated `if let`
    // Option-unpacking inside the loop and lets the compiler see the branch
    // as unconditionally absent or present for the duration of the call.
    let mut count: u32 = 0;
    if let Some(cursor_val) = cursor {
        for id in ids.iter() {
            if id <= cursor_val {
                // Skip every id at or below the cursor; the index is
                // ascending so all qualifying ids come after this run.
                continue;
            }
            result.push_back(id);
            count += 1;
            if count >= page_size {
                break;
            }
        }
    } else {
        for id in ids.iter() {
            result.push_back(id);
            count += 1;
            if count >= page_size {
                break;
            }
        }
    }
    result
}

/// Maximum number of will ids that a single address may have in its owner or
/// beneficiary index vector (`OwnerWills` / `BeneficiaryWills`).
///
/// Soroban persistent ledger entries have an upper bound on their serialized
/// size. An unbounded `Vec<u64>` index would eventually exceed that ceiling,
/// causing the append to fail mid-`create_will` — after the token transfer has
/// already succeeded — and permanently blocking any further creates for that
/// address. Capping the vector well below the theoretical limit prevents that
/// hard failure.
///
/// 1 000 entries × 8 bytes each = 8 KB of raw id data, comfortably inside
/// Soroban's max entry size and large enough to accommodate any realistic
/// on-chain use case.
///
/// When the cap is reached, [`WillError::TooManyWills`] is returned before the
/// token transfer happens, so no funds are ever locked in an un-indexable will.
#[cfg(not(test))]
pub const MAX_WILLS_PER_INDEX: u32 = 1_000;

/// Lowered cap used in unit tests so the limit can be exercised without
/// creating thousands of wills. Must stay >= `BATCH_MAX` (10) so a batch
/// filling a single owner's index to the batch-size limit in one call
/// doesn't spuriously trip this cap first.
#[cfg(test)]
pub const MAX_WILLS_PER_INDEX: u32 = 10;

/// Maximum number of status transitions retained per will in its
/// `WillHistory` entry.
///
/// Every recorded transition is appended to a single persistent vector, so a
/// will that cycles Active → Triggered → Active through repeated emergency
/// check-ins would otherwise grow that entry without bound: the write path
/// eventually risks the per-entry ledger size limit, and the read path
/// (`get_will_history`) deserialises and returns the whole trail in one call
/// with no way for a caller to page through it (#392).
///
/// A cap is preferred over a paged storage layout here because a will's
/// lifecycle is bounded in practice — the transitions are `create`, the
/// `check_in` / `emergency_checkin` / `trigger` / `release` / `cancel` family,
/// and a handful of guardian and settings updates — while the number of
/// *repeats* is what grows. Keeping the newest [`MAX_HISTORY_ENTRIES`]
/// transitions preserves every entry a reader actually needs (the current
/// state and how it got there) and bounds the entry at a few kilobytes,
/// comfortably inside Soroban's max entry size.
///
/// When the cap is reached the **oldest** entry is dropped, so the retained
/// trail is always the most recent [`MAX_HISTORY_ENTRIES`] transitions. This is
/// a deliberate trade of audit completeness for bounded storage: consumers who
/// need the full history should follow the off-chain event log, which is
/// append-only and never trimmed.
pub const MAX_HISTORY_ENTRIES: u32 = 50;

/// Maximum number of wills returned per page.
pub const MAX_PAGE_SIZE: u32 = 50;

/// Allocates and persists the next history sequence number for `will_id`
/// (#500). Starts at `1` so `0` can unambiguously mean "no entries yet" for
/// any caller that wants it.
fn next_history_seq(env: &Env, will_id: u64) -> u64 {
    let key = DataKey::WillHistorySeq(will_id);
    let stored: u64 = env.storage().persistent().get(&key).unwrap_or(0);
    // A missing (or lapsed) counter must not silently restart numbering while
    // retained history already contains larger sequences (#244). Fall back to
    // the largest seq present in the trail so numbering stays monotonic.
    let floor = if stored == 0 {
        max_retained_history_seq(env, will_id)
    } else {
        stored
    };
    let next = match floor.checked_add(1) {
        Some(n) => n,
        None => panic_with_error!(env, WillError::ArithmeticOverflow),
    };
    env.storage().persistent().set(&key, &next);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    next
}

/// Returns the largest `seq` present in `will_id`'s retained history, or `0`
/// when the trail is empty or absent.
fn max_retained_history_seq(env: &Env, will_id: u64) -> u64 {
    let history: Vec<WillStatusTransition> = env
        .storage()
        .persistent()
        .get(&DataKey::WillHistory(will_id))
        .unwrap_or_else(|| Vec::new(env));
    let mut max_seq: u64 = 0;
    for entry in history.iter() {
        if entry.seq > max_seq {
            max_seq = entry.seq;
        }
    }
    max_seq
}

/// Appends a status transition entry to `will_id`'s on-chain audit trail.
///
/// Stamps the entry with the next value from `will_id`'s dedicated sequence
/// counter (#500) -- any `seq` already set on `transition` is overwritten, so
/// callers never need to (and cannot accidentally mis-)track sequencing
/// themselves. This is what lets a reader distinguish "this entry was
/// trimmed" (a gap in `seq`) from "nothing changed here", which a purely
/// positional read of the trail cannot do once [`MAX_HISTORY_ENTRIES`]
/// trimming has shifted every later entry's index.
///
/// Trims the oldest entries once the trail reaches [`MAX_HISTORY_ENTRIES`] so
/// the persistent entry stays bounded (see that constant for the rationale).
pub fn append_history(env: &Env, will_id: u64, transition: &WillStatusTransition) {
    let mut transition = transition.clone();
    transition.seq = next_history_seq(env, will_id);

    let key = DataKey::WillHistory(will_id);
    let mut history: Vec<WillStatusTransition> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    history.push_back(transition);
    // Drop from the front until the trail fits the cap. A `while` loop rather
    // than a single indexed removal keeps this correct if a future change
    // appends more than one entry per call.
    while history.len() > MAX_HISTORY_ENTRIES {
        history.remove(0);
    }
    env.storage().persistent().set(&key, &history);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

/// Returns the retained audit trail for `will_id`.
///
/// The trail holds at most [`MAX_HISTORY_ENTRIES`] transitions — the most
/// recent ones. Callers that want a bounded slice can page through it with
/// [`paginate_history`] instead of taking the whole vector.
pub fn get_history(env: &Env, will_id: u64) -> Vec<WillStatusTransition> {
    let key = DataKey::WillHistory(will_id);
    let history: Option<Vec<WillStatusTransition>> = env.storage().persistent().get(&key);
    if history.is_some() {
        // A read of a live will's trail counts as activity for retention, so
        // the trail and its counter stay recoverable together (#244).
        refresh_history_ttl(env, will_id);
    }
    history.unwrap_or_else(|| Vec::new(env))
}

/// Returns the retained-history bounds for `will_id` (#304).
///
/// Reads only the `WillHistory` entry (plus the archived marker to tell an
/// explicitly archived trail apart from a missing one) — it never scans the
/// will registry, so its read footprint is constant regardless of how many
/// wills exist.
///
/// # Semantics
///
/// - **Retained**: the trail holds at least one entry. `retained_count` is the
///   number of entries currently stored (at most [`MAX_HISTORY_ENTRIES`]),
///   `first_seq` is the smallest retained `seq` and `last_seq` the largest.
///   A client can compare a cursor against `first_seq` to detect a trimmed
///   gap: a cursor strictly below `first_seq - 1` predates the retention
///   window, so entries between the cursor and `first_seq` were dropped.
/// - **Empty**: the will exists (or the trail was never written) but no
///   entries are retained. `retained_count == 0`, both bounds are `None`.
/// - **Archived**: the will was explicitly archived via [`archive_will`],
///   which drops its trail. Reported with `archived == true` so callers do
///   not conflate it with a never-written trail.
///
/// All sequence bounds are `u64`, matching the widened cursor type used by
/// [`paginate_history`] (#205), so future cursor widening needs no change
/// here.
pub fn history_bounds(env: &Env, will_id: u64) -> crate::types::HistoryBounds {
    let archived = env
        .storage()
        .persistent()
        .has(&DataKey::ArchivedWill(will_id));
    let history: Vec<WillStatusTransition> = env
        .storage()
        .persistent()
        .get(&DataKey::WillHistory(will_id))
        .unwrap_or_else(|| Vec::new(env));

    let retained_count = history.len();
    if retained_count == 0 {
        return crate::types::HistoryBounds {
            retained_count: 0,
            first_seq: None,
            last_seq: None,
            archived,
        };
    }

    let mut first_seq = u64::MAX;
    let mut last_seq = 0u64;
    for entry in history.iter() {
        if entry.seq < first_seq {
            first_seq = entry.seq;
        }
        if entry.seq > last_seq {
            last_seq = entry.seq;
        }
    }

    crate::types::HistoryBounds {
        retained_count,
        first_seq: Some(first_seq),
        last_seq: Some(last_seq),
        archived,
    }
}

/// Returns a bounded page of `will_id`'s audit trail, oldest-first.
///
/// `cursor` is an optional sequence number (`WillStatusTransition::seq`).
/// Results include only entries whose `seq` is **strictly greater than** the
/// cursor, so the caller can page forward by passing the `seq` of the last
/// entry it received. Pass `None` (or `Some(0)`) to start from the beginning.
/// `limit` is capped at [`MAX_PAGE_SIZE`], matching the other paginated reads
/// in this contract.
///
/// Unlike a positional index cursor, a seq-based cursor is stable across
/// history trimming: when [`MAX_HISTORY_ENTRIES`] is reached and the oldest
/// entries are dropped, no existing `seq` value shifts, so a client that
/// stored the seq of the last-seen entry will never skip or re-read entries
/// on the next call (#59).
///
/// The returned page is unchanged by [`history_bounds`] (#304): bounds are a
/// separate, read-only diagnostic that lets a client detect a trimmed gap
/// before paging.
pub fn paginate_history(
    env: &Env,
    will_id: u64,
    cursor: Option<u64>,
    limit: u32,
) -> Vec<WillStatusTransition> {
    let history = get_history(env, will_id);
    let page_size = limit.min(MAX_PAGE_SIZE);
    let mut result = Vec::new(env);

    if page_size == 0 {
        return result;
    }

    // Treat the cursor as a seq value: include entries with seq > cursor.
    // `None` and `Some(0)` both start from the beginning because seq
    // counters start at 1.
    let after_seq = cursor.unwrap_or(0);

    let mut count: u32 = 0;
    for entry in history.iter() {
        if entry.seq > after_seq {
            result.push_back(entry);
            count += 1;
            if count >= page_size {
                break;
            }
        }
    }
    result
}

/// Returns a bounded page of compact transition headers (`seq`, `from_status`,
/// `to_status`) for `will_id`, oldest-first (#472).
///
/// Shares the exact `seq`-based cursor, `limit` cap, and TTL refresh semantics
/// of [`paginate_history`] while omitting `will_id`, `actor`, `action`, and
/// `timestamp`.
pub fn paginate_history_headers(
    env: &Env,
    will_id: u64,
    cursor: Option<u64>,
    limit: u32,
) -> Vec<crate::types::WillStatusTransitionHeader> {
    let page = paginate_history(env, will_id, cursor, limit);
    let mut headers = Vec::new(env);
    for entry in page.iter() {
        headers.push_back(crate::types::WillStatusTransitionHeader {
            seq: entry.seq,
            from_status: entry.from_status,
            to_status: entry.to_status,
        });
    }
    headers
}

/// Archives a will by moving it to the archived storage and removing it from
/// active storage and indexes. The archived will's TTL is not extended, so it
/// will eventually be garbage-collected by Soroban's state archival system.
///
/// # History and guardian votes do not survive archival
///
/// Archival drops the will's `WillHistory` entry and every `GuardianVote` /
/// `GuardianCancelVote` entry belonging to its guardians, rather than leaving
/// them to outlive the will (#393). It also removes the will's id from the
/// `TriggeredWills` index when the will was `Triggered` at archival time
/// (`unindex_triggered_will`, below). Together these mean archiving a will
/// leaves no pending guardian vote or triggered-state entry that could
/// become live again if the archival were ever reversed (#462) — there is
/// nothing left to reactivate. This is a deliberate decision, not an
/// oversight:
///
/// - **The entries would be unreachable anyway.** `load_will` only ever reads
///   the `Will` key, so a retained `WillHistory` entry describes a will no
///   query can resolve — `get_will_history` is the sole reader, and the
///   archived will it describes is not loadable. Keeping it costs rent for an
///   orphan.
/// - **They keep occupying ledger state until they expire.** A history entry
///   and up to `MAX_GUARDIANS` vote entries per cycle survive for the ~60 days
///   their last TTL bump bought them. An attacker cannot profit from that, but
///   a permissionless caller triggering archival on many settled wills would
///   strand the entries of all of them at once.
/// - **The off-chain record is the durable one.** Every state-mutating entry
///   point publishes an event, and the archived `Will` itself retains the final
///   status, balances, and parties until Soroban's state archival collects it.
///   On-chain history is a convenience for the live lifecycle, not the
///   permanent audit record.
///
/// Consumers that read history after archival — the `archive_will` docs point
/// at the audit trail as a post-release recovery path — must use the off-chain
/// event log instead. That guidance is updated there to match.
pub fn archive_will(env: &Env, will: &Will) {
    // Move will to archived storage with managed persistent storage TTL
    let archival_key = DataKey::ArchivedWill(will.id);
    env.storage().persistent().set(&archival_key, will);
    env.storage()
        .persistent()
        .extend_ttl(&archival_key, LIFETIME_THRESHOLD, BUMP_AMOUNT);

    // Remove from active storage
    let active_key = DataKey::Will(will.id);
    env.storage().persistent().remove(&active_key);
    bump_stats_epoch(env);

    // Remove from owner index, reusing the shared helper so the TTL is bumped
    // consistently with every other removal path (fixes #332).
    remove_owner_index(env, &will.owner, will.id);

    // Remove from the per-owner, per-status index (#77): the will may be in
    // Released, Cancelled, or Settled when archive_will is called, so sweep
    // all buckets to avoid leaving a dangling id behind.
    remove_owner_status_index_all(env, &will.owner, will.id);

    // If the will was in Triggered status, remove it from the global
    // TriggeredWills index so keepers/indexers never see a dangling id
    // pointing at an entry that no longer resolves via load_will (fixes #331).
    if matches!(will.status, WillStatus::Triggered) {
        unindex_triggered_will(env, will.id);
    }

    // Remove from beneficiary indexes
    for beneficiary in will.beneficiaries.iter() {
        remove_beneficiary_index(env, &beneficiary.address, will.id);
    }

    // Remove from guardian indexes (#443)
    for guardian in will.guardians.iter() {
        remove_guardian_index(env, &guardian.address, will.id);
    }

    // Drop the per-will auxiliary entries, which `save_will` and
    // `reset_guardian_votes` only clean up while the will is still live. Left
    // behind, they would point at a will that `load_will` can no longer
    // resolve while occupying ledger state for the rest of their TTL (#393).
    //
    // Every guardian on the will is swept, not just the ones the will's vote
    // counters say voted: `reset_guardian_votes` skips the removals entirely
    // when the count is zero, and a will that reached a terminal state through
    // `distribute` or `merge_wills` has had its counters zeroed while vote
    // entries from the cycle that triggered it may still be present. Up to
    // `MAX_GUARDIANS` x 2 removals, and `remove` on an absent key is a no-op.
    for guardian in will.guardians.iter() {
        let address = guardian.address;
        env.storage()
            .persistent()
            .remove(&DataKey::GuardianVote(will.id, address.clone()));
        env.storage()
            .persistent()
            .remove(&DataKey::GuardianCancelVote(will.id, address));
    }

    env.storage()
        .persistent()
        .remove(&DataKey::WillHistory(will.id));
    // The seq counter is just as unreachable as the trail it numbers once
    // the will itself is gone, for the same reasons (#500).
    env.storage()
        .persistent()
        .remove(&DataKey::WillHistorySeq(will.id));
}

/// Loads an archived will by id from persistent storage.
pub fn load_archived_will(env: &Env, will_id: u64) -> Result<Will, WillError> {
    let key = DataKey::ArchivedWill(will_id);
    let raw: Val = env
        .storage()
        .persistent()
        .get(&key)
        .ok_or(WillError::WillNotFound)?;
    migration::decode_will(env, &raw)
}

/// Extends the persistent storage TTL of an archived will record.
pub fn extend_archived_will_ttl(env: &Env, will_id: u64) -> Result<(), WillError> {
    let key = DataKey::ArchivedWill(will_id);
    if !env.storage().persistent().has(&key) {
        return Err(WillError::WillNotFound);
    }
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
    Ok(())
}

/// Records (or overwrites) the amount of `token` still owed to `recipient`
/// from `will_id`, because `distribute`'s transfer to them failed (#459).
pub fn set_failed_payout(
    env: &Env,
    will_id: u64,
    token: &Address,
    recipient: &Address,
    amount: i128,
) {
    let key = DataKey::FailedPayout(will_id, token.clone(), recipient.clone());
    env.storage().persistent().set(&key, &amount);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

/// Reads the amount still owed for `(will_id, token, recipient)`, or `None`
/// if nothing is recorded (never failed, or already retried successfully).
pub fn get_failed_payout(
    env: &Env,
    will_id: u64,
    token: &Address,
    recipient: &Address,
) -> Option<i128> {
    let key = DataKey::FailedPayout(will_id, token.clone(), recipient.clone());
    env.storage().persistent().get(&key)
}

/// Clears a failed-payout record once `retry_failed_payout` has delivered it.
pub fn remove_failed_payout(env: &Env, will_id: u64, token: &Address, recipient: &Address) {
    let key = DataKey::FailedPayout(will_id, token.clone(), recipient.clone());
    env.storage().persistent().remove(&key);
}

/// Records a deferred **owner refund** for `(will_id, token, owner)` (#213).
///
/// Owner-refund paths (`cancel_will`, `refund_unconfirmed_will`,
/// `guardian_cancel_pending_will`) use the same `FailedPayout` ledger as
/// beneficiary distributions so that one unavailable token cannot roll back
/// the refunds of every other token: the transfer is attempted, and on
/// failure the outstanding amount is recorded here instead of panicking.
///
/// The record is keyed by the will id, token and the owner as recipient, so
/// it is exactly-once recoverable through the existing
/// `retry_failed_payout` / [`get_failed_payout`] / [`remove_failed_payout`]
/// machinery — a retry delivers the amount and clears the record, and a
/// second retry finds nothing left to pay.
///
/// Amounts are **accumulated** rather than overwritten: if a refund for the
/// same tuple is deferred more than once (for example a partially delivered
/// refund followed by another failure), the recorded liability is the sum of
/// everything still owed, never just the latest attempt.
pub fn record_failed_owner_refund(
    env: &Env,
    will_id: u64,
    token: &Address,
    owner: &Address,
    amount: i128,
) {
    if amount <= 0 {
        return;
    }
    let key = DataKey::FailedPayout(will_id, token.clone(), owner.clone());
    let outstanding: i128 = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or(0)
        .saturating_add(amount);
    env.storage().persistent().set(&key, &outstanding);
    env.storage()
        .persistent()
        .extend_ttl(&key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
}

/// Migrates the complete owner portfolio from `old_owner` to `new_owner`.
///
/// This transfers both indexes:
/// - `DataKey::OwnerWills(old_owner)` → `DataKey::OwnerWills(new_owner)`
/// - `DataKey::OwnerStatusWills(old_owner, status)` for all six `WillStatus`
///   variants → corresponding `DataKey::OwnerStatusWills(new_owner, status)`
///
/// The transfer is **additive**: if `new_owner` already has entries in any of
/// these indexes, the ids from `old_owner`'s lists are merged in (deduped)
/// rather than overwritten.  Once all ids have been moved the old keys are
/// removed to reclaim storage rent.
///
/// Called by `WillContract::migrate_owner_portfolio`, which requires auth from
/// `old_owner` and validates that `old_owner != new_owner`.
pub fn migrate_owner_portfolio(env: &Env, old_owner: &Address, new_owner: &Address) {
    // ── OwnerWills ──────────────────────────────────────────────────────────
    let old_key = DataKey::OwnerWills(old_owner.clone());
    let old_ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&old_key)
        .unwrap_or_else(|| Vec::new(env));

    if !old_ids.is_empty() {
        let new_key = DataKey::OwnerWills(new_owner.clone());
        let mut new_ids: Vec<u64> = env
            .storage()
            .persistent()
            .get(&new_key)
            .unwrap_or_else(|| Vec::new(env));

        for id in old_ids.iter() {
            if !new_ids.contains(id) {
                new_ids.push_back(id);
            }
        }

        env.storage().persistent().set(&new_key, &new_ids);
        env.storage()
            .persistent()
            .extend_ttl(&new_key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
        env.storage().persistent().remove(&old_key);
    }

    // ── OwnerStatusWills (all six status buckets) ────────────────────────────
    for status in [
        WillStatus::PendingConfirmation,
        WillStatus::Active,
        WillStatus::Triggered,
        WillStatus::Released,
        WillStatus::Cancelled,
        WillStatus::Settled,
    ] {
        let old_status_key = DataKey::OwnerStatusWills(old_owner.clone(), status.clone());
        let old_status_ids: Vec<u64> = match env.storage().persistent().get(&old_status_key) {
            Some(v) => v,
            None => continue,
        };

        if old_status_ids.is_empty() {
            env.storage().persistent().remove(&old_status_key);
            continue;
        }

        let new_status_key = DataKey::OwnerStatusWills(new_owner.clone(), status);
        let mut new_status_ids: Vec<u64> = env
            .storage()
            .persistent()
            .get(&new_status_key)
            .unwrap_or_else(|| Vec::new(env));

        for id in old_status_ids.iter() {
            if !new_status_ids.contains(id) {
                new_status_ids.push_back(id);
            }
        }

        env.storage()
            .persistent()
            .set(&new_status_key, &new_status_ids);
        env.storage()
            .persistent()
            .extend_ttl(&new_status_key, LIFETIME_THRESHOLD, BUMP_AMOUNT);
        env.storage().persistent().remove(&old_status_key);
    }

    // Issue #207: persist the discovery alias. `Will.owner` is deliberately
    // left unchanged — it remains the authorization/refund owner — but every
    // subsequent index write for those wills arrives under that old address.
    // The alias redirects those writes (and dashboard reads) to the
    // destination portfolio so migrated discovery stays coherent through
    // trigger/cancel/release/archive. Chains (A→B→C) are followed by
    // `discovery_owner`, so repeated migrations work without rewriting older
    // aliases.
    env.storage()
        .persistent()
        .set(&DataKey::OwnerDiscoveryAlias(old_owner.clone()), new_owner);
}
