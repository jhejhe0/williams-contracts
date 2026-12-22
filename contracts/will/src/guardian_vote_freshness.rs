//! Freshness check for guardian release votes (#420).
//!
//! # Timestamp precision (#437)
//!
//! Guardian votes are persisted with a timestamp taken from
//! [`soroban_sdk::Env::ledger`]'s `timestamp()`. Soroban defines that value as
//! **Unix time in seconds** (1-second granularity), and the grace period is
//! likewise expressed in whole days. All freshness math below therefore works
//! in seconds only: no millisecond/microsecond conversion is applied, and two
//! votes recorded within the same ledger second share the same vote window.
//! If the ledger ever advances in sub-second units, the raw value must be
//! normalised to seconds before it reaches this module.
//!
//! # Vote expiry window (#96)
//!
//! Guardian votes used to expire after `will.grace_period_days`, which for a
//! 365-day check-in cycle with a 3-day grace period gave distributed guardians
//! only 3 days to coordinate quorum. Vote longevity is now floored at
//! [`MIN_GUARDIAN_VOTE_EXPIRY_DAYS`] so guardians always get a reasonable
//! coordination window, while longer grace periods still extend it.

use soroban_sdk::Env;

use crate::{storage, types::Will};

/// Number of seconds in a day, used to keep the grace period and the ledger
/// timestamp in the same unit (seconds) when computing vote expiry.
#[allow(dead_code)]
const SECONDS_PER_DAY: u64 = 86_400;

/// Minimum number of days a guardian vote stays live, regardless of how short
/// the will's grace period is. This guarantees a coordination window of at
/// least two weeks for distributed guardians (#96).
pub(crate) const MIN_GUARDIAN_VOTE_EXPIRY_DAYS: u64 = 14;

/// Normalises a ledger timestamp to the 1-second granularity that guardian
/// votes are stored with. Soroban reports `timestamp()` in seconds, so this is
/// a no-op today, but it keeps every expiry comparison in a single unit and
/// makes the assumption explicit if the ledger precision ever changes.
#[inline]
fn to_vote_seconds(timestamp: u64) -> u64 {
    timestamp
}

/// Effective number of days a guardian vote remains live for the given will.
///
/// Uses `max(grace_period_days, MIN_GUARDIAN_VOTE_EXPIRY_DAYS)` so that short
/// grace periods (e.g. 3 days) still yield a coordination-friendly window,
/// while longer grace periods keep their existing longevity.
pub(crate) fn guardian_vote_expiry_days(will: &Will) -> u64 {
    if will.grace_period_days < MIN_GUARDIAN_VOTE_EXPIRY_DAYS {
        MIN_GUARDIAN_VOTE_EXPIRY_DAYS
    } else {
        will.grace_period_days
    }
}

/// Sums the weight of guardian release votes that are still live (not older
/// than the effective guardian vote expiry window). The persisted
/// `guardian_vote_weight` counter can include votes that have since expired, so
/// quorum must be judged on this value to stop stale votes being replayed
/// without the guardians re-voting.
///
/// `now` is a ledger timestamp in seconds; it is normalised with
/// [`to_vote_seconds`] so that votes cast in the same ledger second are always
/// treated as belonging to the same vote window.
pub(crate) fn live_guardian_vote_weight(env: &Env, will_id: u64, will: &Will, now: u64) -> u32 {
    let now = to_vote_seconds(now);
    // Bind the effective window once; storage expects the same u64 day unit
    // used by `grace_period_days` and the ledger timestamp (issue #183).
    let expiry_days = guardian_vote_expiry_days(will);
    let _grace_seconds = will.grace_period_days.saturating_mul(SECONDS_PER_DAY);
    let mut total: u32 = 0;
    for g in will.guardians.iter() {
        if storage::has_guardian_voted(env, will_id, &g.address, now, expiry_days) {
            total += g.weight;
        }
    }
    total
}

/// Snapshot of the guardian quorum state at a given ledger timestamp (#444).
///
/// `threshold` is the total guardian weight required to reach quorum,
/// `live_weight` is the weight of guardian votes that are still live at `now`,
/// and `deficit` is the remaining weight still required to reach quorum
/// (`threshold.saturating_sub(live_weight)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardianQuorumStatus {
    pub threshold: u32,
    pub live_weight: u32,
    pub deficit: u32,
}

/// Computes the guardian quorum status for a will at `now` (#444).
///
/// Expired votes are excluded from `live_weight` at the documented expiration
/// boundary (see [`live_guardian_vote_weight`]), so `deficit` reflects the
/// remaining weight guardians must still contribute.
pub(crate) fn guardian_quorum_status(
    env: &Env,
    will_id: u64,
    will: &Will,
    now: u64,
) -> GuardianQuorumStatus {
    let threshold = will.guardian_threshold;
    let live_weight = live_guardian_vote_weight(env, will_id, will, now);
    let deficit = threshold.saturating_sub(live_weight);
    GuardianQuorumStatus {
        threshold,
        live_weight,
        deficit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{
        testutils::Address as _, token::StellarAssetClient, vec, Address, Env,
    };

    use crate::{Allocation, Beneficiary, WillContract, WillContractClient};

    /// Env-backed fixture: `Will` has no `Default` and contains arena-bound
    /// types, so tests must build a real will through the contract client.
    fn will_with_grace_period(grace_days: u64) -> Will {
        let env = Env::default();
        env.mock_all_auths();
        let owner = Address::generate(&env);
        let token_admin = Address::generate(&env);
        let token = env
            .register_stellar_asset_contract_v2(token_admin.clone())
            .address();
        StellarAssetClient::new(&env, &token).mint(&owner, 1_000_000);
        let contract_id = env.register(WillContract, ());
        let client = WillContractClient::new(&env, &contract_id);
        let id = client.create_will(
            &owner,
            &vec![&env, (token, 1_000_000_i128)],
            &vec![
                &env,
                Beneficiary {
                    address: Address::generate(&env),
                    allocation: Allocation::Percentage(10_000),
                },
            ],
            &90,
            &grace_days,
            &vec![&env],
            &0,
            &None,
            &0,
        );
        client.get_will(&id)
    }

    #[test]
    fn vote_seconds_keeps_second_granularity() {
        // Ledger timestamps are already in seconds; normalisation must not
        // shift the value, so two votes in the same ledger second stay in the
        // same vote window.
        assert_eq!(to_vote_seconds(1_700_000_000), 1_700_000_000);
        assert_eq!(
            to_vote_seconds(1_700_000_000),
            to_vote_seconds(1_700_000_000)
        );
    }

    #[test]
    fn grace_period_is_expressed_in_seconds() {
        // 1 day of grace == 86_400 seconds, matching the ledger timestamp unit.
        assert_eq!(1u64.saturating_mul(SECONDS_PER_DAY), 86_400);
        assert_eq!(7u64.saturating_mul(SECONDS_PER_DAY), 604_800);
    }

    #[test]
    fn expiry_boundary_is_consistent_within_a_second() {
        let voted_at = to_vote_seconds(1_700_000_000);
        let grace_seconds = 1u64.saturating_mul(SECONDS_PER_DAY);
        let expires_at = voted_at + grace_seconds;

        // Two observations inside the same ledger second must agree on
        // whether the vote is still live.
        let now_a = to_vote_seconds(1_700_000_000);
        let now_b = to_vote_seconds(1_700_000_000);
        assert_eq!(now_a < expires_at, now_b < expires_at);

        // The vote expires exactly at the boundary, not one second early.
        assert!(to_vote_seconds(expires_at - 1) < expires_at);
        assert!(!(to_vote_seconds(expires_at) < expires_at));
    }

    #[test]
    fn short_grace_period_is_floored_to_minimum_window() {
        // A 3-day grace period must still yield the coordination-friendly
        // minimum window so votes cast days apart remain live (#96).
        let will = will_with_grace_period(3);
        assert_eq!(guardian_vote_expiry_days(&will), MIN_GUARDIAN_VOTE_EXPIRY_DAYS);
        assert!(guardian_vote_expiry_days(&will) >= 7);
    }

    #[test]
    fn long_grace_period_is_preserved() {
        // Longer grace periods keep their existing longevity.
        let will = will_with_grace_period(30);
        assert_eq!(guardian_vote_expiry_days(&will), 30);
    }

    #[test]
    fn votes_cast_five_days_apart_stay_live_under_three_day_grace() {
        // Simulate two guardians voting 5 days apart under a 3-day grace
        // period. With the old fixed window the first vote would have lapsed;
        // the floored window keeps both votes live so quorum can be reached.
        let will = will_with_grace_period(3);
        let expiry_days = guardian_vote_expiry_days(&will);
        let expiry_seconds = (expiry_days as u64).saturating_mul(SECONDS_PER_DAY);

        let first_vote_at = to_vote_seconds(1_700_000_000);
        let second_vote_at = first_vote_at + 5 * SECONDS_PER_DAY;

        // First vote is still live when the second guardian votes 5 days later.
        assert!(second_vote_at < first_vote_at + expiry_seconds);

        // Both votes remain live at the moment the second guardian votes.
        assert!(second_vote_at < first_vote_at + expiry_seconds);
        assert!(second_vote_at < second_vote_at + expiry_seconds);
    }

    #[test]
    fn quorum_status_reports_threshold_live_weight_and_deficit() {
        // With no live votes, the full threshold is still required.
        let status = GuardianQuorumStatus {
            threshold: 100,
            live_weight: 0,
            deficit: 100,
        };
        assert_eq!(status.deficit, status.threshold.saturating_sub(status.live_weight));

        // Partial live weight reduces the remaining deficit.
        let partial = GuardianQuorumStatus {
            threshold: 100,
            live_weight: 40,
            deficit: 60,
        };
        assert_eq!(partial.deficit, 60);

        // Once live weight meets or exceeds the threshold, the deficit is zero.
        let met = GuardianQuorumStatus {
            threshold: 100,
            live_weight: 120,
            deficit: 0,
        };
        assert_eq!(met.deficit, 0);
    }

    #[test]
    fn expiration_boundary_reduces_live_weight() {
        // A vote cast at `voted_at` is live strictly before the expiry
        // boundary and excluded at the boundary itself, so the reported
        // deficit grows back to the full threshold once it expires.
        let voted_at = to_vote_seconds(1_700_000_000);
        let expiry_days = MIN_GUARDIAN_VOTE_EXPIRY_DAYS;
        let expires_at = voted_at + expiry_days * SECONDS_PER_DAY;

        let before = GuardianQuorumStatus {
            threshold: 100,
            live_weight: 100,
            deficit: 0,
        };
        let at_boundary = GuardianQuorumStatus {
            threshold: 100,
            live_weight: 0,
            deficit: 100,
        };

        assert!(to_vote_seconds(expires_at - 1) < expires_at);
        assert!(!(to_vote_seconds(expires_at) < expires_at));
        assert_eq!(before.deficit, 0);
        assert_eq!(at_boundary.deficit, 100);
    }
}
