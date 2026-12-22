<img src="./docs/logo.svg" alt="Williams" width="56" height="56" />

# Williams-contracts

**Trustless on-chain inheritance on Stellar Soroban**

[![Rust](https://img.shields.io/badge/Rust-1.84%2B%20(tested%20toolchain)-orange?logo=rust)](https://www.rust-lang.org/)
[![Soroban SDK](https://img.shields.io/badge/Soroban%20SDK-28.0.0-7D00FF)](https://developers.stellar.org/docs/build/smart-contracts)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](./LICENSE)
[![Security Policy](https://img.shields.io/badge/Security-Policy-blue.svg)](./SECURITY.md)
[![Stellar Testnet](https://img.shields.io/badge/Stellar-Testnet-08b5e5?logo=stellar)](https://developers.stellar.org/docs/networks)

**Live app: [williams.vercel.app](https://williams.vercel.app/)**

## What is Williams

Williams is a trustless, on-chain inheritance protocol for Stellar Soroban. It lets anyone lock USDC (or any SEP-41 compliant token) into a smart contract, name beneficiaries with percentage splits, and set a check-in period. If the owner stops checking in, the contract automatically releases the funds to the beneficiaries after a grace period — no lawyer, no court, no middleman.

## How it works

1. **Create a will.** The owner calls `create_will`, locking a token balance and specifying beneficiaries (with percentage shares), a check-in period (e.g. 90 days), and a grace period (e.g. 7 days).
2. **Check in.** The owner calls `check_in` periodically, before the deadline, to reset the countdown and prove they are still active.
3. **Trigger.** If the owner misses a check-in deadline, anyone can call `trigger_will`, which starts the grace period. The grace period is measured from the missed deadline itself, not from when `trigger_will` is called, so release becomes available at `last_checkin + checkin_period + grace_period` regardless of keeper delays.
4. **Prove you're alive.** During the grace period, the owner can call `emergency_checkin` to cancel the trigger and reset the countdown.
5. **Release.** If the grace period expires without an emergency check-in, anyone can call `release_inheritance`, which distributes the locked balance to every beneficiary proportionally, in one transaction.
6. **Cancel anytime.** While the will is active, the owner can call `cancel_will` to withdraw the full balance.
7. **Update beneficiaries.** While active, the owner can call `update_beneficiaries` to change who inherits and in what proportions.
8. **Guardian override.** A will can name up to 3 guardians. Once the will's guardian threshold is reached (2 by default, configurable per will), their `guardian_trigger` calls force an immediate release — useful if the owner is known to be incapacitated rather than simply inactive. See [docs/adr/0001-guardian-threshold.md](./docs/adr/0001-guardian-threshold.md) for the rationale behind the 2-of-3 default, its known limitations, and how it relates to the proposed configurable M-of-N guardian feature.

### Supported Tokens & Fee-on-Transfer Warning

Williams requires standard **SEP-41 compliant tokens** without transfer fees (`balance_transferred == amount`).

> [!WARNING]
> **Fee-on-transfer, deflationary, and rebasing tokens are strictly unsupported.**
> The contract assumes that a transfer of `amount` increases its balance by exactly `amount`. If a token charges a transfer tax or burns tokens on transfer, the contract receives less than the amount tracked in its internal balances. At release or cancellation time, payout transactions will fail due to balance shortfalls (e.g. `DistributionMismatch` or contract insolvency), trapping funds. Do not deposit non-standard or fee-bearing tokens.

## Tech Stack

- **Rust** 1.84.0 (pinned via [`rust-toolchain.toml`](./rust-toolchain.toml)) — this is the toolchain version CI tests against; older compilers are not verified
- **soroban-sdk** 28.0.0 (pinned in the workspace [`Cargo.toml`](./Cargo.toml))
- **stellar-cli** 22.0.0 for building and deploying to Soroban networks
- **Stellar Quickstart** image `stellar/quickstart:v425.0.0` for the local sandbox

## Tested toolchain matrix

Identical source and `Cargo.lock` revisions must produce identical build and
local-host behaviour. The versions below are the ones this repository is
validated against; CI and the local scripts consume these exact versions
rather than `stable`/`latest`.

| Component | Version | Where it is pinned |
|---|---|---|
| Rust toolchain | `1.84.0` | [`rust-toolchain.toml`](./rust-toolchain.toml) |
| `wasm32v1-none` target | bundled with the toolchain | [`rust-toolchain.toml`](./rust-toolchain.toml) |
| `soroban-sdk` | `28.0.0` | [`Cargo.toml`](./Cargo.toml) |
| `stellar-cli` | `22.0.0` | `.github/workflows/scripts-check.yml`, `.github/workflows/test.yml` |
| Quickstart sandbox image | `stellar/quickstart:v425.0.0` | `SANDBOX_IMAGE` default in [`scripts/run-deploy-sandbox.sh`](./scripts/run-deploy-sandbox.sh) |

> [!IMPORTANT]
> These versions are only "tested" once the full documented checks have been
> run against them and the results recorded (see
> [Updating the toolchain matrix](#updating-the-toolchain-matrix)). Do not
> change a row in this table without re-running that validation.

## Local Setup

```bash
# Install Rust (if you don't already have it)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# rust-toolchain.toml pins the compiler and the wasm32v1-none target;
# rustup installs both automatically on first use in the repo.

# Install the pinned Stellar CLI (22.0.0, compatible with soroban-sdk 28)
cargo install --locked stellar-cli --version 22.0.0

# Clone and test
git clone https://github.com/willi-d7/williams-contracts.git
cd williams-contracts
cargo test
cargo clippy --all-targets -- -D warnings
```

Verify your local versions match the matrix before reporting build issues:

```bash
rustc --version          # rustc 1.84.0 (...)
cargo --version          # cargo 1.84.0 (...)
stellar --version        # stellar 22.0.0 (...)
docker image inspect stellar/quickstart:v425.0.0 --format '{{.Id}}'
```

### Updating the toolchain matrix

A matrix update is a deliberate, reviewed change — never a side effect of a
dependency bump. To change any pinned version:

1. Update the pin itself (`rust-toolchain.toml`, `Cargo.toml`, the workflow
   `stellar-cli` version, or the `SANDBOX_IMAGE` default).
2. Update the table above and the badges at the top of this README.
3. Re-run the **full** validation on the new matrix and capture the output:
   - native: `cargo test --workspace` and
     `cargo clippy --all-targets -- -D warnings`
   - WASM: `cargo build --workspace --release --target wasm32v1-none`
     (and the size check in [docs/WASM_SIZE.md](./docs/WASM_SIZE.md))
   - local host: `./scripts/run-deploy-sandbox.sh` against the pinned
     quickstart image, exercising deploy and a sample invocation
4. Record the exact versions (`rustc --version`, `stellar --version`, the
   quickstart image digest) alongside the results in the pull request.
5. Only then merge. Source review alone cannot select a proven version.

### Task runner (recommended)

This repo ships a [`justfile`](./justfile) with the exact commands CI runs, so you don't have to remember or copy them from this README. Install [`just`](https://github.com/casey/just#installation), then:

```bash
just --list    # see every available recipe
just test      # cargo test --workspace
just lint      # cargo clippy --all-targets -- -D warnings (CI's exact flags)
just build     # cargo build --workspace --release --target wasm32v1-none
just fmt       # cargo fmt --all
just ci        # run everything CI runs, in order
```

If you don't have `just` installed, the raw `cargo` commands above work identically.

## Resource costs

Every entry point is profiled for the resources Soroban bills — CPU
instructions, ledger entries read and written, and storage rent:

```bash
cargo test -p will --lib profile -- --nocapture
```

See [docs/RESOURCE_COSTS.md](./docs/RESOURCE_COSTS.md) for the current numbers,
what drives each entry point's cost, and the storage layout trade-offs behind
them. The release build profile is separately tuned for `.wasm` binary size
(deploy cost) — see [docs/WASM_SIZE.md](./docs/WASM_SIZE.md).

## Testing and fuzzing

`cargo test` runs the unit and regression suites registered as modules in
`contracts/will/src/lib.rs` — the property-based `fuzz_test` module, the
`allocation_test` module, and the per-issue regression modules — alongside a
`proptest` suite that drives `create_will` and `update_beneficiaries` with
malformed and edge-case input, checking that the contract never aborts and that
an accepted will always satisfies its documented invariants.

For deeper, coverage-guided fuzzing there are `cargo-fuzz` targets under
[`fuzz/`](./fuzz). `fuzz/Cargo.toml` registers seven `[[bin]]` targets:

| Target | Status |
|---|---|
| `create_will` | Working |
| `update_beneficiaries` | Working |
| `merge_wills` | Working |
| `split_will` | Working |
| `multi_token_distribution` | Working |
| `release_inheritance` | Present but broken — not validated coverage |
| `reveal_and_claim` | Present but broken — not validated coverage |

```bash
cargo install cargo-fuzz
cd fuzz && cargo +nightly fuzz run create_will
```

See [docs/FUZZING.md](./docs/FUZZING.md) for the invariants that are checked,
how to reproduce and minimise a crash, and how to add a target.

## Contract Constants

The following limits are defined as `pub const` in `lib.rs` and re-exported from the crate root. They are the canonical source of truth — off-chain tooling, test harnesses, and SDK integrations should import them directly rather than hardcoding duplicates that can silently drift out of sync.

### Public constants

These are exported and safe to import from the crate root.

| Constant | Value | Meaning |
|---|---|---|
| `MAX_BENEFICIARIES` | `10` | Maximum number of beneficiaries per will — see [the FAQ](#faq-why-is-there-a-beneficiary-limit) |
| `MAX_GUARDIAN_WEIGHT` | `1000000` | Maximum vote weight a single guardian may be given via `update_guardians_weighted`. A weight of `0` is rejected with `InvalidGuardianThreshold` (code `20`), not normalised |

```rust
use will::MAX_BENEFICIARIES;
```

### Internal limits

These are private to the crate and are **not** importable. They are listed here for reference only; do not depend on them from off-chain code.

| Constant | Value | Meaning |
|---|---|---|
| `MAX_GUARDIANS` | `3` | Maximum number of guardians per will (private to the crate, not exported) |
| `GUARDIAN_THRESHOLD` | `2` | Default number of guardian votes required to force an early release (private to the crate, not exported) |

> **Beneficiary limit:** a will can name at most **10 beneficiaries**.
> `create_will`, `batch_create_wills`, `update_beneficiaries` and
> `update_will_settings` reject an 11th with `TooManyBeneficiaries` (code `12`);
> `merge_wills` rejects a merge that would exceed it with
> `MergeWouldExceedLimits` (code `16`). The diagnostic log records the
> supplied count and the limit, so it shows up when you simulate the
> transaction. Validate the list length client-side before submitting.

### FAQ: why is there a beneficiary limit?

`release_inheritance` pays every beneficiary in **one transaction**, with one
token transfer per beneficiary and token. Soroban caps the CPU instructions,
memory and ledger entries a single transaction may use. If the list had no
upper bound, a will could grow until its release no longer fits in those
limits. At that point nobody could release the funds, and they would stay
locked for good. Ten beneficiaries, combined with `MAX_TOKENS` tokens, stays
comfortably inside the budget measured in
[docs/RESOURCE_COSTS.md](./docs/RESOURCE_COSTS.md).

If you need more than 10 heirs, you can:

- **Split across several wills.** Create more than one will, each with at most
  10 beneficiaries, or use `split_will` on an existing one.
- **Nest the distribution.** Name an intermediary address, such as a
  multisig or another contract, as a single beneficiary and distribute
  further from there.

## Contract Functions

Generated from `contracts/will/src/lib.rs` by `scripts/gen-api-table.py`; CI runs it with `--check` so signature drift fails the build. See the doc comments in `lib.rs` for behaviour.

<!-- api-table:begin -->
| Function | Parameters | Returns |
|---|---|---|
| `create_will` | `owner`, `tokens`, `beneficiaries`, `checkin_period_days`, `grace_period_days`, `guardians`, `guardian_threshold`, `keeper_bounty_bps`, `confirmation_delay_seconds` | `u64` |
| `confirm_will` | `will_id`, `owner` | — |
| `refund_unconfirmed_will` | `will_id` | — |
| `guardian_cancel_pending_will` | `will_id`, `guardian` | — |
| `check_in` | `will_id`, `caller` | — |
| `set_delegate` | `will_id`, `owner`, `delegate` | — |
| `set_keeper_bounty_token` | `will_id`, `owner`, `token` | — |
| `batch_check_in` | `will_ids`, `caller` | — |
| `trigger_will` | `will_id` | — |
| `emergency_checkin` | `will_id`, `owner` | — |
| `request_grace_extension` | `will_id`, `owner`, `extra_days` | — |
| `release_inheritance` | `will_id`, `caller` | — |
| `retry_failed_payout` | `will_id`, `token`, `recipient` | — |
| `batch_retry_failed_payouts` | `requests` | `Vec<FailedPayoutRequest>` |
| `redirect_failed_payout` | `will_id`, `token`, `old_recipient`, `new_recipient`, `caller` | — |
| `cancel_will` | `will_id`, `owner` | — |
| `close_will` | `will_id`, `owner` | — |
| `update_beneficiaries` | `will_id`, `owner`, `beneficiaries` | — |
| `renounce_beneficiary` | `will_id`, `beneficiary` | — |
| `update_guardians` | `will_id`, `owner`, `guardians` | — |
| `update_guardians_weighted` | `will_id`, `owner`, `guardians`, `guardian_threshold` | — |
| `update_periods` | `will_id`, `owner`, `checkin_period_days`, `grace_period_days` | — |
| `update_will_settings` | `will_id`, `owner`, `beneficiaries`, `guardians`, `checkin_period_days`, `grace_period_days` | — |
| `top_up` | `will_id`, `owner`, `token`, `amount` | — |
| `get_contract_version` | `_env` | `u32` |
| `get_will` | `will_id` | `Will` |
| `get_will_status` | `will_id` | `WillStatus` |
| `get_time_until_deadline` | `will_id` | `Option<i64>` |
| `get_guardian_vote_status` | `will_id`, `guardian` | `Option<GuardianVoteRecord>` |
| `get_guardian_votes` | `will_id` | `Vec<(Address, GuardianVoteRecord)>` |
| `get_protocol_stats` | — | `ProtocolStats` |
| `audit_protocol_stats` | — | `ProtocolStatsAudit` |
| `repair_protocol_stats` | `caller` | `ProtocolStats` |
| `recompute_protocol_stats_chunk` | `start_id`, `batch_size` | `(ProtocolStats, u64, bool)` |
| `get_triggered_wills` | `cursor`, `limit` | `Vec<u64>` |
| `get_wills_by_owner` | `owner`, `cursor`, `limit` | `Vec<Will>` |
| `get_owner_stats` | `owner` | `OwnerStats` |
| `get_wills_by_owner_and_status` | `owner`, `status`, `cursor`, `limit` | `Vec<Will>` |
| `get_owner_status_page` | `owner`, `status`, `cursor`, `limit` | `WillPage` |
| `get_wills_by_beneficiary` | `beneficiary`, `cursor`, `limit` | `Vec<Will>` |
| `get_wills` | `ids` | `Vec<Will>` |
| `guardian_trigger` | `will_id`, `guardian`, `reason` | — |
| `guardian_cancel_trigger` | `will_id`, `guardian` | — |
| `accept_guardian_role` | `will_id`, `guardian` | — |
| `reject_guardian_role` | `will_id`, `guardian` | — |
| `reset_guardian_consent` | `will_id`, `guardian` | — |
| `clone_will` | `source_will_id`, `owner`, `tokens` | `u64` |
| `batch_create_wills` | `owner`, `will_specs` | `Vec<u64>` |
| `migrate_will` | `will_id`, `owner` | — |
| `migrate_owner_portfolio` | `old_owner`, `new_owner` | — |
| `merge_wills` | `owner`, `will_id_a`, `will_id_b` | — |
| `get_will_history` | `will_id` | `Vec<WillStatusTransition>` |
| `get_will_history_page` | `will_id`, `cursor`, `limit` | `Vec<WillStatusTransition>` |
| `archive_will` | `will_id` | — |
| `get_archived_will` | `will_id` | `Will` |
| `extend_archived_will_ttl` | `will_id` | — |
| `split_will` | `will_id`, `owner`, `beneficiaries_to_split`, `tokens` | `u64` |
| `add_hashed_beneficiary` | `will_id`, `owner`, `commitment`, `percentage` | — |
| `reveal_and_claim` | `will_id`, `claimant`, `preimage` | — |
<!-- api-table:end -->

### Release safety

- **One payout per will.** A will is distributed at most once: `release_inheritance`, `guardian_trigger` and the internal `distribute` all refuse a will that is no longer `Active`/`Triggered`. `reveal_and_claim` deducts the hashed beneficiary's share from the will's token balance, so a later release cannot pay it again.
- **Guardian votes are deduplicated.** Vote weight and count are recomputed from per-guardian records on every vote, so each guardian counts at most once and expired votes drop out; re-voting after expiry refreshes the vote instead of adding to it. The same applies to `guardian_cancel_trigger`.
- **Keeper bounty comes out of the will.** The bounty is deducted from the estate before the beneficiary split rather than paid on top of it. By default it is deducted **proportionally from every token the will holds** — each token contributes `floor(balance * keeper_bounty_bps / 10_000)` of itself — so a keeper's incentive scales with the estate's whole value instead of whichever token was locked first (#109). The owner can instead concentrate the whole bounty on one token (e.g. the native asset, to cover the keeper's gas) with `set_keeper_bounty_token`.
- **Balances are conserved and rounding is deterministic (#32).** For every token, `keeper_bounty + sum(beneficiary_shares) + owner_refund + hashed_reserve == token_balance` strictly holds with zero dust stranded in the contract, or the release aborts with `DistributionMismatch`. Each of the first `N - 1` percentage beneficiaries receives `floor(remaining * basis_points / 10_000)` via integer truncation toward zero, leaving at most `N - 1` stroops of rounding remainder per token. The final `Allocation::Percentage` beneficiary in `will.beneficiaries` deterministically absorbs `percentage_remaining` (their proportional share plus the rounding remainder) across every token held by the will; for `FixedAmount`-only wills, any unallocated remainder is refunded to the will's owner.
- **Delegate role separation (#31).** `set_delegate` rejects self-delegation (`delegate == owner`) and contract-self-delegation (`delegate == env.current_contract_address()`) with `WillError::InvalidDelegate` (code `59`; code `58` is `UnclaimedHashedBeneficiary`). Guardians and beneficiaries remain eligible to serve as delegates when the owner wishes to delegate routine `check_in` maintenance, because a delegate's authority is strictly confined to resetting the check-in timer.

`checkin_period_days` and `grace_period_days` passed to `create_will` must each be at least `1` day (and at most `MAX_PERIOD_DAYS`); a value of `0` panics with `WillError::InvalidPeriod`.

## Contract Events

Every state-mutating entry point publishes exactly one event so that off-chain indexers and SDK consumers can reconstruct will history without re-simulating transactions. The topic is a tuple of `(symbol, will_id)` unless noted otherwise. Payload fields are listed in order.

| Entry point | Topic symbol | Payload |
|---|---|---|
| `create_will` | `"created"` | `(owner: Address, token_count: u32, beneficiaries: Vec<Beneficiary>, checkin_deadline: u64)` |
| `confirm_will` | `"confirmed"` | `owner: Address` |
| `check_in` | `"checkin"` | `(owner: Address, next_deadline: u64)` |
| `trigger_will` | `"triggered"` | `grace_period_ends: u64` |
| `emergency_checkin` | `"emerg"` | `(owner: Address, next_deadline: u64)` |
| `release_inheritance` | `"released"` | `(token_count: u32, beneficiaries_count: u32)` |
| `cancel_will` | `"cancelled"` | `(owner: Address, token_count: u32)` |
| `update_beneficiaries` | `"benefup"` | `(owner: Address, beneficiary_count: u32, beneficiaries: Vec<Beneficiary>)` |
| `update_guardians` | `"guardup"` | `(owner: Address, guardians: Vec<Guardian>)` |
| `update_will_settings` | `"setupd"` | `(owner: Address, update_fields: Vec<Symbol>)` — also emits `"guardup"` when guardians change |
| `close_will` | `"closed"` | `owner: Address` |
| `top_up` | `"topup"` | `(owner: Address, token: Address, amount: i128, new_balance: i128)` |
| `guardian_trigger` | `"gvote"` | `(guardian: Address, weight: u32, total_weight: u32, reason: GuardianVoteReason)` |
| `accept_guardian_role` | `"gaccept"` | `guardian: Address` |
| `reject_guardian_role` | `"greject"` | `guardian: Address` |
| `guardian_cancel` (cancel vote) | `"gcvote"` | `(guardian: Address, weight: u32, total_weight: u32)` |
| `guardian_cancel` (quorum reached) | `"gcancel"` | `(guardian: Address, next_deadline: u64)` |
| `merge_wills` | `"merged"` | `(owner: Address, consumed_will_id: u64, new_balance: i128, beneficiaries: Vec<Beneficiary>)` — topic uses surviving will id |
| `migrate_will` | `"migrated"` | `(owner: Address, from_version: u32, to_version: u32)` |
| `clone_will` | `"cloned"` | `(source_id: u64, owner: Address)` — topic uses new will id |
| `batch_create_wills` | `"batch"` | `will_ids: Vec<u64>` — topic is `(symbol, owner)` instead of `(symbol, will_id)` |
| `archive_will` | `"archived"` | `owner: Address` |
| `update_will_settings` (periods) | `"periodu"` | `(owner: Address, new_checkin_period_days: u64, new_grace_period_days: u64, next_deadline: u64)` |
| `renounce_inheritance` | `"renounce"` | `(beneficiary: Address, owner: Address, beneficiaries: Vec<Beneficiary>)` |
| `keeper_bounty` | `"bounty"` | `(keeper: Address, amount: i128)` |
| `split_will` | `"split"` | `(new_id: u64, owner: Address, split_amount: i128)` — topic uses original will id |
| `reveal_and_claim` | `"hclaim"` | `(claimant: Address, amount: i128)` |
| `set_delegate` | `"delegset"` | `(owner: Address, delegate: Address)` |
| `clear_delegate` | `"delegclr"` | `owner: Address` |
| `batch_checkin` | `"batchchk"` | `(will_ids: Vec<u64>, count: u32)` — topic is `(symbol, owner)` instead of `(symbol, will_id)` |

The canonical source of truth for each event's exact topic and payload is [`contracts/will/src/events.rs`](./contracts/will/src/events.rs).

### Reading wills and Soroban's archival model (issue #166)

`get_will` and `get_wills_by_owner` / `get_wills_by_beneficiary` read a will's
persistent entry via `storage::load_will`, which returns
`WillError::WillNotFound` whenever the key is absent.

Soroban's persistent-storage API does **not** expose *why* a key is absent, so
`WillNotFound` intentionally conflates three situations that are
indistinguishable on-chain with soroban-sdk 22:

1. **Never created** — the will id was never allocated.
2. **Explicitly archived** — the will reached a terminal state and was moved
   to the `ArchivedWill` namespace by `archive_will`.
3. **TTL-archived by the network** — a terminal will's entry stopped renewing
   its TTL (see `storage::save_will`) and was archived by Soroban once its TTL
   hit zero. On the live network, an invocation that touches an archived entry
   fails at the host level before contract code runs; in the test host it
   surfaces as a plain `None`.

**Consumers should therefore treat `WillNotFound` as "no readable will at this
id"** — it cannot distinguish a will that exists but needs to be restored (or
was explicitly archived) from one that never existed. This is documented on
`storage::load_will` and the `get_will` entry point; a dedicated
`WillArchived` error code is deferred until the SDK exposes an archived-entry
probe. See [issue #166](https://github.com/Williams/williams-contracts/issues/166)
for the full context.

These three situations are **distinct** and require different responses:

| Situation | What happened | Correct response |
|---|---|---|
| **Never created** | The will id was never allocated | Nothing to recover; verify the id |
| **Explicitly archived** | `archive_will` moved a terminal will to the `ArchivedWill` namespace | Read it with `get_archived_will`; `archive_will` is an application-level operation, not a network restoration |
| **TTL-archived by the network** | Soroban archived the persistent entry after its TTL hit zero | Restore the existing ledger entry (see the runbook below) |

> [!IMPORTANT]
> **Do not deploy a new contract as a recovery shortcut.** A fresh deployment
> has a different contract id and none of the existing ledger state, so it
> cannot recover an archived instance or will. Network restoration recovers the
> *existing* contract instance and its keys in place.

For the operational recovery procedure — read-only diagnosis, identifying the
ledger keys to restore, simulation and restoration with the required
authorization and fees, and post-restoration verification that leaves
beneficiary and accounting state untouched — see the
[network-archived state restoration runbook](./docs/RESTORATION_RUNBOOK.md).
It is version-verified against the [tested toolchain matrix](#tested-toolchain-matrix)
and covers preserving failed-payout liabilities across restoration.
=======

### What `archive_will` removes

`archive_will` is permissionless: once a will is `Released`, `Cancelled` or
`Settled` (closed via `close_will`), any
account may call it to reclaim storage. Beyond the will entry and the
owner/beneficiary/Triggered indexes, it also drops the will's on-chain
`WillHistory` entry and every `GuardianVote` / `GuardianCancelVote` entry
belonging to its guardians.

**History does not survive archival.** Those keys are only ever read to describe
a *live* will, so retaining them would strand ledger state — paid for out of the
protocol's rent — for entries no query can resolve. Consumers that need the
audit trail after a will is archived must use the **off-chain event log**,
which is append-only and never trimmed; the archived `Will` itself keeps the
final status, balances, and parties until Soroban's state archival collects it.
In particular, `get_will_history` returns an empty trail for an archived will
and must not be used as a post-archival recovery path. See
[issue #393](https://github.com/Williams/williams-contracts/issues/393).

## Error Codes

Every failure mode is a `#[contracterror]` variant of `WillError`
(defined in [`contracts/will/src/errors.rs`](./contracts/will/src/errors.rs)),
surfaced to callers as a stable numeric code so SDK and app consumers can
match on the code without parsing panic messages. Note that a few codes are
intentionally shared by more than one variant below — check the error's
context (which entry point raised it, and the will's current state) to
disambiguate.

| Code | Variant | Meaning |
|---|---|---|
| 1 | `WillNotFound` | No will exists for the given identifier. |
| 2 | `NotOwner` | The caller is not the owner of the will. |
| 3 | `WillNotActive` | The requested action requires the will to be `Active`. |
| 4 | `WillNotTriggered` | The requested action requires the will to be `Triggered`. |
| 5 | `GracePeriodNotExpired` | `release_inheritance` was called before the grace period elapsed. |
| 6 | `GracePeriodExpired` | `emergency_checkin` (or `guardian_cancel_trigger`) was called after the grace period already elapsed. A `Triggered` will can no longer be returned to `Active` once the grace period is over. |
| 7 | `InvalidPercentages` | Beneficiary percentages did not sum to exactly 10,000 basis points. |
| 8 | `AlreadyVoted` | The guardian has already voted to trigger this will. |
| 9 | `NotGuardian` | The caller is not a designated guardian of this will. |
| 10 | `CheckinNotDue` | `trigger_will` was called before the check-in deadline passed. |
| 11 | `ZeroAmount` | An amount of zero (or less) was supplied where a positive amount is required. |
| 12 | `TooManyBeneficiaries` | The beneficiary list was empty or exceeded `MAX_BENEFICIARIES` (10), or the guardian/token list exceeded its cap. See [the FAQ](#faq-why-is-there-a-beneficiary-limit). |
| 12 | `TooManyBeneficiaries` | A list-length cap was exceeded: a `beneficiaries` list that is empty or longer than `MAX_BENEFICIARIES`, a `guardians` list longer than `MAX_GUARDIANS`, or a `batch_create_wills` spec list that is empty or longer than `BATCH_MAX`. Token-list bounds are **not** reported here — those raise `InvalidTokenCount`. |
| 13 | `WillNotSettled` | The requested action requires the will to be `Released`, `Cancelled` or `Settled`. |
| 14 | `WillNotBothActive` | Both wills in a merge must be `Active`. |
| 15 | `SameWillId` | The same will id was supplied for both sides of a merge. |
| 16 | `MergeWouldExceedLimits` | Merging would exceed the maximum beneficiaries or guardians. |
| 17 | `OwnerCannotBeGuardian` | The owner cannot designate themselves as a guardian of their own will. |
| 18 | `BeneficiaryNotFound` | A beneficiary is not found in the will's beneficiary list. |
| 19 | `KeeperBountyExceedsMax` | Keeper bounty basis points exceed the maximum allowed (100 bps / 1%). |
| 20 | `InvalidGuardianThreshold` | `guardian_threshold` is outside the range the guardian list can reach. Quorum is compared against accumulated guardian **weight**, so the range is `1..=guardians.len()` for unweighted lists and `1..=sum(weights)` for lists installed via `update_guardians_weighted`. Also raised when shrinking a non-empty guardian list would leave the stored threshold unreachable. |
| 21 | `FixedAmountExceedsBalance` | The sum of every `Allocation::FixedAmount` entry exceeds the will's **primary-token** balance. A `FixedAmount`-only will is allowed to leave headroom unaccounted for (reserved for a later `add_hashed_beneficiary`, otherwise refunded to the owner at release) — only an over-commitment is an error. |
| 22 | `InvalidPercentage` | A beneficiary percentage is not in the valid range (1..=10000 basis points). |
| 23 | `WillNotReleased` | The requested action requires the will to be `Released`. |
| 24 | `NotSameOwner` | Cannot merge: both wills must be owned by the same address. |
| 25 | `InvalidPeriod` | A check-in or grace period was zero, or long enough that the resulting deadline could not be represented as a ledger timestamp. |
| 26 | `DuplicateGuardian` | The same address was supplied more than once in a guardian list. |
| 27 | `GuardianCooldownActive` | The guardian-list cooldown has not yet elapsed; `guardian_trigger` is blocked until the cooldown period passes after the last guardian-list change. |
| 28 | `InvalidToken` | A supplied token address does not respond to a read-only `decimals()` probe, indicating it is not a valid SEP-41 token. |
| 29 | `DuplicateBeneficiary` | The same beneficiary address was supplied more than once. |
| 30 | `WillNotConfirmed` | `confirm_will` was called on a will that is not `PendingConfirmation`. |
| 31 | `ConfirmationWindowExpired` | `confirm_will` was called after the confirmation deadline elapsed. |
| 32 | `TooManyIds` | `get_wills` was called with more ids than `MAX_GET_WILLS_IDS`. |
| 33 | `InsufficientBalance` | `split_will` was asked to move more of a token than the will currently holds of it. |
| 34 | `InvalidSplit` | `split_will` was called with an empty beneficiary-to-split list, or a split that would leave the source or new will with an invalid state. |
| 35 | `InvalidPreimage` | `reveal_and_claim` was called with a pre-image that does not start with the claimant's XDR-encoded address or does not match any stored `HashedBeneficiary` commitment on the will, or `add_hashed_beneficiary` was given a commitment that is not 32 bytes. |
| 35 | `InvalidPreimage` | `reveal_and_claim` was called with a 64-byte pre-image whose SHA-256 does not match any stored `HashedBeneficiary` commitment on the will. |
| 36 | `AlreadyClaimed` | `reveal_and_claim` was called for a hashed beneficiary slot that has already been claimed. |
| 37 | `TooManyWills` | An owner or beneficiary index list is already at `MAX_WILLS_PER_INDEX` and cannot accept another will id. |
| 38 | `GuardianNotConsented` | A guardian has not accepted their role and cannot vote. |
| 39 | `DistributionMismatch` | The computed payouts for a token did not sum to exactly the will's balance of that token; the release is aborted instead of losing or over-drawing funds. |
| 51 | `UnsupportedSchemaVersion` | A stored will matches neither the current `Will` layout nor any known legacy layout. |
| 52 | `PrimaryTokenMismatch` | Cannot merge: the two wills' primary tokens differ. |
| 40 | `DuplicateToken` | The same token address was supplied more than once in a `tokens` list. |
| 41 | `BatchTooLarge` | A `batch_check_in` call supplied more than `MAX_BATCH_CHECK_IN` (50) will ids. |
| 42 | `InvalidTokenCount` | The token list supplied to `create_will`, `clone_will`, `split_will`, or `batch_create_wills` was empty, or contained more than `MAX_TOKENS` entries. Also raised by `top_up` when the token is not already in the will's `balances` map and that map already holds `MAX_TOKENS` distinct tokens; topping up an already-held token stays allowed at the cap. |
| 43 | `InvalidPreimageLength` | `reveal_and_claim` was called with a pre-image that is not exactly 32 bytes, so its SHA-256 could never match a stored commitment. |
| 44 | `InvalidCommitmentLength` | A hashed-beneficiary commitment was not exactly 32 bytes (a SHA-256 digest) and could never be matched by a pre-image. |
| 45 | `DuplicateCommitment` | The same commitment hash is already registered on the will, making the second slot unreachable. |
| 46 | `PreimageAddressMismatch` | A `reveal_and_claim` pre-image was not bound to the `claimant` address, so a third party could replay it and take the reserved share. |
| 47 | `MergeWithHashedBeneficiaries` | `merge_wills` was called while either will still had an unrevealed hashed beneficiary, whose committed percentage a merge cannot carry across. |
| 48 | `DuplicateWillId` | A `batch_check_in` `will_ids` list named the same will more than once. |
| 49 | `InvalidConsentTransition` | `accept_guardian_role` was called by a guardian who had already `Rejected` the role, which is terminal. |
| 50 | `NoFailedPayout` | `retry_failed_payout` was called for a `(will_id, token, recipient)` tuple with no recorded failed payout. |
| 51 | `UnsupportedSchemaVersion` | A stored will could not be decoded as the current `Will` layout or any known legacy layout. |
| 52 | `PrimaryTokenMismatch` | Cannot merge: the two wills' primary tokens differ. |
| 53 | `GuardianCancelInProgress` | A guardian-list update was attempted while guardian-cancel votes were still recorded against the current list (#488). |
| 54 | `ConfirmationWindowNotExpired` | `refund_unconfirmed_will` was called before the confirmation deadline plus grace margin had elapsed (#40). |
| 55 | `ArithmeticOverflow` | A timestamp or deadline calculation overflowed `u64`; checked helpers panic with this error rather than wrapping silently (#16). |
| 56 | `InvalidBountyToken` | `set_keeper_bounty_token` named a token the will does not currently hold (#109). |
| 57 | `NotAuthorized` | `redirect_failed_payout` was called by an address that is neither the recorded failed-payout recipient nor the will's owner (#19). |
| 58 | `UnclaimedHashedBeneficiary` | `archive_will` was called on a `Released` will that still contains hashed beneficiaries whose shares have not been claimed via `reveal_and_claim`. Archiving would destroy the will entry that `reveal_and_claim` depends on, permanently trapping those reserved funds (#1). |

## Contract spec artifact

A versioned, machine-readable export of the contract's public interface —
every entry-point signature plus the `Will`, `Beneficiary`, `Guardian`,
`WillStatus`, and `WillError` types — is committed under
[`spec/`](./spec) as `will-v<crate-version>.json`. It's how
[`williams-sdk`](https://github.com/Williams/williams-sdk) detects when its
TypeScript types and XDR encoders have drifted from the deployed contract.

Regenerate it after any change to a public entry point or shared type:

```bash
./scripts/export-spec.sh
```

A new file is committed per crate version rather than overwriting the
previous one, so SDK maintainers can diff any two versions. The `Spec
Export` GitHub Actions workflow (`.github/workflows/spec-export.yml`) also
runs this on pushes to `main` that touch the contract, and attaches the
resulting JSON to tagged GitHub Releases. See [`spec/README.md`](./spec/README.md)
for the full update process.

## Testnet Deployment

The deployed contract ID for Stellar Testnet is recorded in [`deployments/testnet.json`](./deployments/testnet.json):

```json
{
  "WillContract": "<contract-id>",
  "network": "testnet",
  "deployedAt": "<ISO-8601 timestamp>"
}
```

Redeploying is automated via [`scripts/deploy-testnet.sh`](./scripts/deploy-testnet.sh), which builds the release wasm, deploys it with `stellar contract deploy`, and rewrites this file with the new contract id and timestamp:

```bash
# One-time: create and fund a testnet identity
stellar keys generate deployer --network testnet --fund

# Build, deploy, and record the result in deployments/testnet.json
DEPLOY_IDENTITY=deployer ./scripts/deploy-testnet.sh
```

Requires `stellar-cli` 22.0.0 (the version pinned in the [tested toolchain matrix](#tested-toolchain-matrix)) and a funded testnet identity passed via `DEPLOY_IDENTITY`. `NETWORK` and `RPC_URL` are optional overrides — see the script header for details.

After running it, review and commit the updated `deployments/testnet.json` on its own — see [CONTRIBUTING.md](./CONTRIBUTING.md#updating-deploymentstestnetjson-after-a-redeploy) for the full checklist. A scheduled (and manually dispatchable) CI job runs the read-only [`scripts/check-testnet-drift.sh`](./scripts/check-testnet-drift.sh) daily, comparing the live contract bytecode hash with this file's `wasmHash`; it exits `1` on demonstrated drift and `2` on RPC/fetch failure or a placeholder record, and never deploys or edits the record — see [Testnet Deployment Drift Check](.github/workflows/testnet-drift-check.yml).

## Documentation

All supplementary docs live under [`docs/`](./docs):

| Document | What it covers |
|---|---|
| [docs/FUZZING.md](./docs/FUZZING.md) | Fuzz-testing setup, invariants checked, how to run `cargo-fuzz` targets, and how to add a new target |
| [docs/RESOURCE_COSTS.md](./docs/RESOURCE_COSTS.md) | Per-entry-point resource profiles (CPU, ledger reads/writes, storage rent) and the storage layout trade-offs behind them |
| [docs/WASM_SIZE.md](./docs/WASM_SIZE.md) | Release build profile tuning for `.wasm` binary size (deploy cost) |
| [docs/SECURITY-REVIEW.md](./docs/SECURITY-REVIEW.md) | Internal security review findings, threat model, and resolved/open items |
| [docs/adr/0001-guardian-threshold.md](./docs/adr/0001-guardian-threshold.md) | ADR: rationale behind the 2-of-3 default guardian threshold, known limitations, and the proposed configurable M-of-N feature |
| [docs/adr/0002-legacy-token-balance-mirror.md](./docs/adr/0002-legacy-token-balance-mirror.md) | ADR: legacy token balance mirror design |
| [docs/adr/0002-total-locked-by-token-scalability.md](./docs/adr/0002-total-locked-by-token-scalability.md) | ADR: scalability trade-offs in the total-locked-by-token protocol stats entry |

## Security Policy

Security reports and responsible disclosure guidelines are documented in [`SECURITY.md`](./SECURITY.md). Please do not open public GitHub issues for security vulnerabilities.

## Contributing via Drips Wave

This repo participates in the **Stellar Wave Program** on [Drips](https://drips.network/wave). Maintainer-tagged issues carry Point values, and contributors who resolve them during an active Wave earn a proportional share of that Wave's reward pool. See [CONTRIBUTING.md](./CONTRIBUTING.md) for the contribution workflow, and <https://drips.network/wave> for how Wave itself works.

## Handsoff notes

> [!NOTE]
> This section preserves the original handoff notes **as history**. Each entry
> keeps its original text and carries a *verified disposition* describing what
> the source at `3210249c79d425b56842a555e77edbf86cdd638f` actually does today.
> Historical notes are not live findings. A disposition of "superseded" or
> "historical" means the claim no longer describes the code; it does **not**
> mean every authorization path has been audited. Genuinely unresolved items
> are listed separately under [Open findings](#open-findings) below.

### Historical notes and dispositions

<!-- handsoff-issue-436 -->
- **#436 (historical):** "Will owner validation is weak: no check that the caller is the will owner before allowing cancellations or updates, relying instead on SDK-side logic"
  - **Disposition: superseded.** Owner validation is enforced on-chain, not by the SDK. `cancel_will` (`contracts/will/src/lib.rs`) calls `owner.require_auth()` and then `load_owned`, which verifies the persisted owner against the supplied address and fails with `WillError::NotOwner` (code `2`) on mismatch. The same `require_auth` + `load_owned` pattern guards the other owner-only entry points (`check_in`, `emergency_checkin`, `update_beneficiaries`, `top_up`, `close_will`, etc.).
  - **Caveat:** this disposition records the owner-auth path only. It is not a claim that all authorization paths (guardians, delegates, keepers, beneficiaries) have been audited — see [#47](https://github.com/willi-d7/williams-contracts/issues/47) for the broader authorization-coverage request.

<!-- handsoff-issue-438 -->
- **#438 (historical):** "allocate_funds returns a Map of beneficiary to share, but the Map insertion order is arbitrary, so distribute must not depend on processing beneficiaries in a specific orde"
  - **Disposition: historical — symbol removed.** No `allocate_funds` symbol exists in the current source. `distribute` builds an ordered **vector transfer plan** (a `Vec` of per-token, per-recipient transfers) rather than a `Map`, so the arbitrary-insertion-order concern does not apply to the current implementation. The deterministic ordering and rounding rules are documented under [Release safety](#release-safety).

<!-- handsoff-issue-115 -->
- **#115 (historical):** "Storage Tombstone Fragmentation Post-Archival Consumes Ledger Rent"
  - **Disposition: retained as audit evidence.** No verified fix is recorded here; treat as an open concern unless closed in the issue tracker.

<!-- handsoff-issue-116 -->
- **#116 (historical):** "Excessive Memory Clone Operations in merge_beneficiaries and merge_guardians"
  - **Disposition: retained as audit evidence.** No verified fix is recorded here; treat as an open concern unless closed in the issue tracker.

<!-- handsoff-issue-65 -->
- **#65 (historical):** "Fixed-Amount Beneficiaries Cannot Receive Secondary Tokens Deposited in Multi-Token Wills"
  - **Disposition: retained as audit evidence.** No verified fix is recorded here; treat as an open concern unless closed in the issue tracker.

<!-- handsoff-issue-67 -->
- **#67 (historical):** "update_guardians_weighted Permits Assigning Zero Weight to Guardians"
  - **Disposition: superseded in part.** `update_guardians_weighted` now normalises a weight of `0` to `1` (see `MAX_GUARDIAN_WEIGHT` in [Contract Constants](#contract-constants)), so a zero-weight guardian is no longer possible.

<!-- handsoff-issue-68 -->
- #68: Guardian Consent Status Survives Unchecked Across Guardian Weight Updates

<!-- handsoff-issue-187 -->
- #187: Allow hashed claims after guardian release without waiting for inactivity deadlines

<!-- handsoff-issue-188 -->
- #188: Avoid the overflowing multiplication in hashed pool share calculation

<!-- handsoff-issue-189 -->
- #189: Keep hashed claim payouts from subtracting already removed protocol totals

<!-- handsoff-issue-190 -->
- #190: Define an allocation-preserving policy for merges with different token portfolios

<!-- handsoff-issue-424 -->
- #424: Expose a bounded status-only batch read

<!-- handsoff-issue-437 -->
- #437: Make emergency check-in report the superseded release deadline

<!-- handsoff-issue-439 -->
- #439: Provide a read-only reason when release is unavailable
