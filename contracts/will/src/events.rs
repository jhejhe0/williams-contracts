//! Contract events published by Williams.
//!
//! Every state-changing entry point publishes exactly one event so that
//! off-chain indexers (such as the Williams SDK/app) can reconstruct will
//! history without re-simulating transactions. That includes the guardian
//! consent transitions: [`guardian_accepted_role`] and
//! [`guardian_rejected_role`] report when a named guardian becomes eligible to
//! vote in `guardian_trigger`, or loses that eligibility.
//!
//! # Cross-network event replay identity
//!
//! `will_id` values are sequential counters local to a single contract
//! deployment (`1, 2, 3, ...`). When an off-chain indexer ingests streams from
//! multiple networks (for example `testnet` and `pubnet`) or multiple
//! contract deployments, `(topic, will_id)` alone will collide across
//! deployments.
//!
//! Indexers must key replay checkpoints and deduplication records on a
//! globally unique tuple combining the **network**, **contract address**, and
//! **event position**:
//!
//! ```text
//! <network>:<contract_id>:<ledger_sequence>:<tx_index>:<event_index>
//! ```
//!
//! For example:
//!
//! ```text
//! testnet:CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC:1234567:0:2
//! ```
//!
//! Keying checkpoints on `(network, contract_id, ledger_sequence, tx_index, event_index)`
//! ensures that:
//! - Events for `will_id = 1` on `testnet` never overwrite or collide with
//!   `will_id = 1` on `pubnet` or a redeployed contract.
//! - Replaying the same ledger range after a restart is idempotent because
//!   identical event positions map to the same checkpoint key.

use soroban_sdk::{symbol_short, Address, Bytes, Env, Symbol, Vec};

use crate::types::{Beneficiary, Guardian, GuardianVoteReason};

/// Published when a new will is created.
///
/// `token_count` is the number of distinct tokens locked at creation time.
///
/// `beneficiaries` is the *full* beneficiary list (address + allocation
/// pairs), not just a count, so an off-chain indexer can reconstruct who a
/// will's beneficiaries are directly from this event, without a follow-up
/// `get_will` call.
///
/// # Payload size tradeoff
///
/// A will is capped at `MAX_BENEFICIARIES` (10) entries by contract
/// validation before this event is ever published, so the list here is
/// always bounded to at most 10 `(Address, Allocation)` pairs — comfortably
/// inside Soroban's per-event payload limit. If `MAX_BENEFICIARIES` is ever
/// raised substantially, this event would need to either truncate the list
/// (documenting that indexers must fall back to `get_will` for the
/// remainder) or split into multiple events; at the current cap, full
/// fidelity is cheap enough that neither is necessary.
pub fn will_created(
    env: &Env,
    will_id: u64,
    owner: &Address,
    token_count: u32,
    beneficiaries: &Vec<Beneficiary>,
    checkin_deadline: u64,
) {
    env.events().publish(
        (symbol_short!("created"), will_id),
        (
            owner.clone(),
            token_count,
            beneficiaries.clone(),
            checkin_deadline,
        ),
    );
}

/// Published when the owner confirms a pending will, moving it to Active (issue #43).
pub fn will_confirmed(env: &Env, will_id: u64, owner: &Address) {
    env.events()
        .publish((symbol_short!("confirmed"), will_id), owner.clone());
}

/// Published when the owner checks in, resetting the check-in deadline.
///
/// Data: `(owner, checked_in_at, next_deadline, seconds_remaining)` so keepers
/// can schedule trigger jobs without extra RPC queries (#127).
pub fn check_in(env: &Env, will_id: u64, owner: &Address, checked_in_at: u64, next_deadline: u64) {
    env.events().publish(
        (symbol_short!("checkin"), will_id),
        (
            owner.clone(),
            checked_in_at,
            next_deadline,
            next_deadline.saturating_sub(checked_in_at),
        ),
    );
}

/// Published when a will is triggered after a missed check-in.
pub fn will_triggered(env: &Env, will_id: u64, grace_period_ends: u64) {
    env.events()
        .publish((symbol_short!("triggered"), will_id), grace_period_ends);
}

/// Published when the owner emergency-checks-in during the grace period,
/// cancelling the trigger.
pub fn emergency_checkin(env: &Env, will_id: u64, owner: &Address, next_deadline: u64) {
    env.events().publish(
        (symbol_short!("emerg"), will_id),
        (owner.clone(), next_deadline),
    );
}

/// Published when `request_grace_extension` stacks additional grace days on a
/// `Triggered` will (#102). Carries the requesting owner, the extension
/// requested, and the new cumulative extension total.
pub fn grace_extension_requested(
    env: &Env,
    will_id: u64,
    owner: &Address,
    extra_days: u64,
    cumulative_extension_days: u64,
) {
    env.events().publish(
        (symbol_short!("grext"), will_id),
        (owner.clone(), extra_days, cumulative_extension_days),
    );
}

/// Published when inheritance is released to all beneficiaries.
///
/// `token_count` is the number of distinct tokens distributed.
pub fn inheritance_released(env: &Env, will_id: u64, token_count: u32, beneficiaries_count: u32) {
    env.events().publish(
        (symbol_short!("released"), will_id),
        (token_count, beneficiaries_count),
    );
}

/// Published when the owner cancels the will and withdraws all token balances.
///
/// `token_count` is the number of distinct tokens refunded.
pub fn will_cancelled(env: &Env, will_id: u64, owner: &Address, token_count: u32) {
    env.events().publish(
        (symbol_short!("cancelled"), will_id),
        (owner.clone(), token_count),
    );
}

/// Published when the owner updates the beneficiary list.
///
/// `beneficiary_count` is the number of entries in the new list, and
/// `beneficiaries` is the full new list (address + basis-point pairs), so
/// off-chain indexers can reconstruct the new split without a follow-up
/// `get_will` call. Kept under Soroban's per-event size limits by relying on
/// `MAX_BENEFICIARIES` (currently 10), which bounds the list length.
pub fn beneficiaries_updated(
    env: &Env,
    will_id: u64,
    owner: &Address,
    beneficiary_count: u32,
    beneficiaries: &Vec<Beneficiary>,
) {
    env.events().publish(
        (symbol_short!("benefup"), will_id),
        (owner.clone(), beneficiary_count, beneficiaries.clone()),
    );
}

/// Published when the owner updates the guardian list.
///
/// `guardians` is the full new guardian list (address + weight pairs), so
/// off-chain indexers can learn the new set without a follow-up `get_will`
/// call, mirroring [`beneficiaries_updated`].
pub fn guardians_updated(env: &Env, will_id: u64, owner: &Address, guardians: &Vec<Guardian>) {
    env.events().publish(
        (symbol_short!("guardup"), will_id),
        (owner.clone(), guardians.clone()),
    );
}

/// Published when the owner closes a Released will, marking it Settled.
pub fn will_closed(env: &Env, will_id: u64, owner: &Address) {
    env.events()
        .publish((symbol_short!("closed"), will_id), owner.clone());
}

/// Published when the owner tops up a specific token's balance in the will.
pub fn top_up(
    env: &Env,
    will_id: u64,
    owner: &Address,
    token: &Address,
    amount: i128,
    new_balance: i128,
) {
    env.events().publish(
        (symbol_short!("topup"), will_id),
        (owner.clone(), token.clone(), amount, new_balance),
    );
}

/// Published each time a guardian votes to trigger an early release.
///
/// Data: `(guardian, weight, total_weight, reason)` where `reason` is the
/// [`GuardianVoteReason`] recorded on-chain for this vote so event-only
/// consumers can distinguish trigger reasons without querying storage.
pub fn guardian_voted(
    env: &Env,
    will_id: u64,
    guardian: &Address,
    weight: u32,
    total_weight: u32,
    reason: GuardianVoteReason,
) {
    env.events().publish(
        (symbol_short!("gvote"), will_id),
        (guardian.clone(), weight, total_weight, reason),
    );
}

/// Published each time a guardian votes to cancel a trigger (return to Active).
pub fn guardian_cancel_voted(
    env: &Env,
    will_id: u64,
    guardian: &Address,
    weight: u32,
    total_weight: u32,
) {
    env.events().publish(
        (symbol_short!("gcvote"), will_id),
        (guardian.clone(), weight, total_weight),
    );
}

/// Published when guardian cancel-trigger votes reach quorum and the will is
/// returned to `Active` status with a fresh check-in deadline.
pub fn guardian_cancelled_trigger(env: &Env, will_id: u64, guardian: &Address, next_deadline: u64) {
    env.events().publish(
        (symbol_short!("gcancel"), will_id),
        (guardian.clone(), next_deadline),
    );
}

/// Published when two wills are merged into one.
///
/// `beneficiaries` is the surviving will's full post-merge beneficiary list
/// (address + allocation pairs, already proportionally recalculated), so an
/// off-chain indexer can reconstruct the new split directly from this event
/// without a follow-up `get_will` call. Bounded by `MAX_BENEFICIARIES`.
pub fn wills_merged(
    env: &Env,
    surviving_will_id: u64,
    consumed_will_id: u64,
    owner: &Address,
    new_balance: i128,
    beneficiaries: &Vec<Beneficiary>,
) {
    env.events().publish(
        (symbol_short!("merged"), surviving_will_id),
        (
            owner.clone(),
            consumed_will_id,
            new_balance,
            beneficiaries.clone(),
        ),
    );
}

/// Published when a will is migrated to a new schema version.
pub fn will_migrated(env: &Env, will_id: u64, owner: &Address, from_version: u32, to_version: u32) {
    env.events().publish(
        (symbol_short!("migrated"), will_id),
        (owner.clone(), from_version, to_version),
    );
}

/// Published when a will is cloned from a template.
pub fn will_cloned(env: &Env, source_id: u64, new_id: u64, owner: &Address) {
    env.events().publish(
        (symbol_short!("cloned"), new_id),
        (source_id, owner.clone()),
    );
}

/// Published when a batch of wills is created in a single transaction.
pub fn batch_created(env: &Env, owner: &Address, will_ids: &soroban_sdk::Vec<u64>) {
    env.events()
        .publish((symbol_short!("batch"), owner.clone()), will_ids.clone());
}

/// Published when a Released or Cancelled will is archived.
///
/// Topics: `("archived", will_id)`.
/// Data: `(owner, timestamp, reason)` where `timestamp` is the ledger time of
/// archival and `reason` is the terminal status the will was archived from:
/// `"released"` or `"cancelled"`. After this event the will no longer appears
/// in `get_will`, `get_wills_by_owner` or `get_wills_by_beneficiary`.
pub fn will_archived(env: &Env, will_id: u64, owner: &Address, timestamp: u64, reason: Symbol) {
    env.events().publish(
        (symbol_short!("archived"), will_id),
        (owner.clone(), timestamp, reason),
    );
}

/// Published when the owner updates the check-in or grace periods.
pub fn periods_updated(
    env: &Env,
    will_id: u64,
    owner: &Address,
    new_checkin_period_days: u64,
    new_grace_period_days: u64,
    next_deadline: u64,
) {
    env.events().publish(
        (symbol_short!("periodu"), will_id),
        (
            owner.clone(),
            new_checkin_period_days,
            new_grace_period_days,
            next_deadline,
        ),
    );
}

/// Published when a beneficiary renounces their inheritance share.
///
/// `beneficiaries` is the will's full post-renunciation beneficiary list
/// (address + allocation pairs, already redistributed), so an off-chain
/// indexer can reconstruct the new split directly from this event without a
/// follow-up `get_will` call. Bounded by `MAX_BENEFICIARIES`.
///
/// `trigger_time` is the will's grace-cycle context at the moment of
/// renunciation: `Some(timestamp)` if the will was `Triggered` (identifying
/// which grace cycle the renunciation applies to), or `None` if it was still
/// `Active`. Without this, a renunciation emitted during a grace period could
/// not be distinguished from one made before the will was ever triggered,
/// making it impossible to reconstruct the effective payout split from the
/// event alone (#487). Renunciation is irreversible once this event is
/// emitted — the redistribution it describes has already been applied to the
/// will's stored beneficiary list.
pub fn beneficiary_renounced(
    env: &Env,
    will_id: u64,
    beneficiary: &Address,
    owner: &Address,
    beneficiaries: &Vec<Beneficiary>,
    trigger_time: Option<u64>,
) {
    env.events().publish(
        (symbol_short!("renounce"), will_id),
        (
            beneficiary.clone(),
            owner.clone(),
            beneficiaries.clone(),
            trigger_time,
        ),
    );
}

/// Published when multiple will settings (beneficiaries, guardians, periods) are updated atomically
/// via [`crate::WillContract::update_will_settings`].
///
/// `update_fields` is a `Vec<Symbol>` listing every field that was changed in this call.
/// The possible symbols are:
///
/// | Symbol     | Meaning                              |
/// |------------|--------------------------------------|
/// | `"benef"`  | Beneficiary list was replaced        |
/// | `"guard"`  | Guardian list was replaced           |
/// | `"checkin"`| Check-in period (days) was changed   |
/// | `"grace"`  | Grace period (days) was changed      |
///
/// This is the **canonical** way to detect which fields changed when using the composite
/// entry point. Inspect `update_fields` for `"guard"` to detect a guardian change made
/// through `update_will_settings`.
///
/// When a guardian change is included, this event is emitted **together with**
/// [`guardians_updated`] so that off-chain consumers subscribed to the dedicated
/// `"guardup"` topic receive the notification consistently, regardless of which
/// entry point (`update_guardians` or `update_will_settings`) made the change.
///
/// This event is **only** emitted when at least one field actually changes: an
/// `update_will_settings` call whose optional parameters are all `None` is a
/// no-op that neither rewrites the will nor publishes this event (#282).
pub fn will_settings_updated(
    env: &Env,
    will_id: u64,
    owner: &Address,
    update_fields: &Vec<Symbol>,
) {
    env.events().publish(
        (symbol_short!("setupd"), will_id),
        (owner.clone(), update_fields.clone()),
    );
}

/// Published when a keeper bounty is paid for calling trigger_will or release_inheritance.
///
/// With a proportional bounty selection (#109) one event is published per
/// token the bounty was paid from; the per-token amounts are the data each
/// token contributed, `floor(balance * keeper_bounty_bps / 10_000)`.
pub fn keeper_bounty_paid(env: &Env, will_id: u64, keeper: &Address, amount: i128) {
    env.events()
        .publish((symbol_short!("bounty"), will_id), (keeper.clone(), amount));
}

/// Published when a will's keeper-bounty token is set or cleared via
/// [`crate::WillContract::set_keeper_bounty_token`] (#109).
///
/// `Some(token)` concentrates the whole bounty on that token; `None` clears a
/// previous selection and restores the default proportional split across every
/// token the will holds.
pub fn keeper_bounty_token_set(env: &Env, will_id: u64, token: &Option<Address>) {
    env.events()
        .publish((symbol_short!("bountytok"), will_id), token.clone());
}

/// Published when part of a released will's balance had no beneficiary left to
/// receive it and was refunded to the owner instead (issue #383).
///
/// This only happens on a `FixedAmount`-only will (no `Allocation::Percentage`
/// beneficiaries), which `assert_valid_allocations` deliberately allows to be
/// under-allocated: the fixed amounts are paid out of the primary token and
/// whatever is left over — including the whole balance of any secondary token,
/// since fixed amounts are denominated in the primary token only — is returned
/// to the owner rather than left stranded in the contract.
pub fn leftover_refunded(env: &Env, will_id: u64, token: &Address, owner: &Address, amount: i128) {
    env.events().publish(
        (symbol_short!("lftback"), will_id),
        (token.clone(), owner.clone(), amount),
    );
}

/// Published when a will is split into two independent wills (issue #45).
///
/// `split_amount` is the amount moved of the *primary* (first) token in a
/// multi-token split; it does not reflect amounts moved of any secondary
/// tokens. An indexer that needs the full per-token breakdown of the new
/// child will (`new_id`) must fall back to `get_will`.
pub fn will_split(env: &Env, original_id: u64, new_id: u64, owner: &Address, split_amount: i128) {
    env.events().publish(
        (symbol_short!("split"), original_id),
        (new_id, owner.clone(), split_amount),
    );
}

/// Published when a hashed-beneficiary reveals their pre-image and claims
/// their share of a specific token (issue #46, #473).
pub fn hashed_claimed(env: &Env, will_id: u64, token: &Address, claimant: &Address, amount: i128) {
    env.events().publish(
        (symbol_short!("hclaim"), will_id),
        (token.clone(), claimant.clone(), amount),
    );
}

/// Published when the owner adds a hashed beneficiary commitment to a will
/// (issue #185). Without this, off-chain indexers reconstructing will state
/// purely from events would silently miss every hashed beneficiary.
pub fn hashed_beneficiary_added(
    env: &Env,
    will_id: u64,
    owner: &Address,
    commitment: &Bytes,
    percentage: u32,
) {
    env.events().publish(
        (symbol_short!("hadd"), will_id),
        (owner.clone(), commitment.clone(), percentage),
    );
}

/// Published when the owner sets or replaces the delegate address that may
/// call `check_in` on their behalf.
pub fn delegate_set(env: &Env, will_id: u64, owner: &Address, delegate: &Address) {
    env.events().publish(
        (symbol_short!("delegset"), will_id),
        (owner.clone(), delegate.clone()),
    );
}

/// Published when the owner clears the will's delegate address.
pub fn delegate_cleared(env: &Env, will_id: u64, owner: &Address) {
    env.events()
        .publish((symbol_short!("delegclr"), will_id), owner.clone());
}

/// Published when a named guardian accepts their role via `accept_guardian_role`.
///
/// Consent is what gates a guardian's `guardian_trigger` vote, so without this
/// event an indexer rebuilding state from events alone cannot tell when a
/// guardian became eligible to vote.
pub fn guardian_accepted_role(env: &Env, will_id: u64, guardian: &Address) {
    env.events()
        .publish((symbol_short!("gaccept"), will_id), guardian.clone());
}

/// Published when a named guardian rejects their role via `reject_guardian_role`.
///
/// A rejected guardian can no longer vote, so this is the event an indexer
/// needs in order to drop them from its set of eligible voters.
pub fn guardian_rejected_role(env: &Env, will_id: u64, guardian: &Address) {
    env.events()
        .publish((symbol_short!("greject"), will_id), guardian.clone());
}

/// Published when a batch check-in resets the deadline for multiple wills in
/// a single transaction.
pub fn batch_checkin(env: &Env, owner: &Address, will_ids: &Vec<u64>, count: u32) {
    env.events().publish(
        (symbol_short!("batchchk"), owner.clone()),
        (will_ids.clone(), count),
    );
}

/// Published when `distribute` cannot deliver `amount` of `token` to
/// `recipient` — the transfer itself failed rather than panicking the whole
/// release (#459). The amount is recorded in storage and can be delivered
/// later via `retry_failed_payout`; every other beneficiary and token in the
/// same `distribute` call is unaffected.
pub fn payout_failed(env: &Env, will_id: u64, token: &Address, recipient: &Address, amount: i128) {
    env.events().publish(
        (symbol_short!("payfail"), will_id),
        (token.clone(), recipient.clone(), amount),
    );
}

/// Published when an owner refund is deferred because the token refused the
/// transfer during `cancel_will`, `refund_unconfirmed_will` or
/// `guardian_cancel_pending_will` (#213).
///
/// The refund is recorded in storage exactly like a failed beneficiary payout
/// and can be recovered later via `retry_failed_payout`; every other token in
/// the same refund loop is unaffected. Indexers can track deferred owner
/// refunds the same way they track deferred beneficiary payouts.
pub fn owner_refund_failed(env: &Env, will_id: u64, token: &Address, owner: &Address, amount: i128) {
    env.events().publish(
        (symbol_short!("ownfail"), will_id),
        (token.clone(), owner.clone(), amount),
    );
}

/// Published when `retry_failed_payout` successfully delivers a previously
/// failed payout (#459). The `fully_resolved` flag indicates whether this
/// retry cleared the recorded failed payout for the exact
/// `(will_id, token, recipient)` tuple. Indexers that need cross-token or
/// cross-recipient completion should query storage, as the contract keeps no
/// reverse index of failed payouts (#107).
pub fn payout_retried(
    env: &Env,
    will_id: u64,
    token: &Address,
    recipient: &Address,
    amount: i128,
    fully_resolved: bool,
) {
    env.events().publish(
        (symbol_short!("payretry"), will_id),
        (token.clone(), recipient.clone(), amount, fully_resolved),
    );
}

/// Published when `redirect_failed_payout` moves a recorded failed payout
/// from one recipient to another under the authorization of the original
/// recipient or the will's owner (#19). The amount is unchanged; a later
/// `retry_failed_payout` for `new_recipient` delivers it there instead.
pub fn payout_redirected(
    env: &Env,
    will_id: u64,
    token: &Address,
    old_recipient: &Address,
    new_recipient: &Address,
    amount: i128,
) {
    env.events().publish(
        (symbol_short!("payredir"), will_id),
        (
            token.clone(),
            old_recipient.clone(),
            new_recipient.clone(),
            amount,
        ),
    );
}

/// Published when an owner migrates their complete will portfolio to a new address.
///
/// Topics: `("portmig", old_owner)`.
/// Data: `new_owner` — the address that now holds the migrated indexes.
///
/// This allows off‑chain indexers to differentiate a simple status reset from a
/// fresh acceptance, which is required for correct consent‑dashboard behavior.
pub fn guardian_reappointed_role(env: &Env, will_id: u64, guardian: &Address) {
    env.events().publish(
        (symbol_short!("guardian_reappointed"), will_id),
        (guardian,),
    );
}

/// Published when a live `Released` will's storage TTL is renewed because it
/// still holds outstanding hashed claim reserves (issue #211).
///
/// Topics: `("keepalive", will_id)`.
/// Data: `(timestamp, remaining_unclaimed_bps)` where `timestamp` is the
/// ledger time of the renewal and `remaining_unclaimed_bps` is the total
/// allocation (in basis points) still claimable by unrevealed hashed
/// beneficiaries at that moment.
///
/// This is a rent-maintenance signal only: it never changes entitlements,
/// beneficiary permissions or the will's status. Fully discharged records
/// (no outstanding hashed reserves) are not kept alive and never emit this
/// event, so terminal rent behaviour is preserved. The payload is fixed-size
/// and bounded regardless of how many hashed reserves remain.
pub fn will_keepalive(env: &Env, will_id: u64, timestamp: u64, remaining_unclaimed_bps: u32) {
    env.events().publish(
        (symbol_short!("keepalive"), will_id),
        (timestamp, remaining_unclaimed_bps),
    );
}

/// Published when `repair_protocol_stats` overwrites stored protocol statistics
/// with a fresh recomputation from on-chain will state.
///
/// Topics: `("statsrep", caller)`.
/// Data: `(caller, before_active_wills, after_active_wills, before_token_count, after_token_count, changed_token_count)`.
///
/// The payload is fixed-size and bounded regardless of how many distinct
/// tokens exist in the protocol, giving clients an observable repair receipt
/// distinct from ordinary incremental accounting.
pub fn protocol_stats_repaired(
    env: &Env,
    caller: &Address,
    before_active_wills: u64,
    after_active_wills: u64,
    before_token_count: u32,
    after_token_count: u32,
    changed_token_count: u32,
) {
    env.events().publish(
        (symbol_short!("statsrep"), caller.clone()),
        (
            caller.clone(),
            before_active_wills,
            after_active_wills,
            before_token_count,
            after_token_count,
            changed_token_count,
        ),
    );
}
