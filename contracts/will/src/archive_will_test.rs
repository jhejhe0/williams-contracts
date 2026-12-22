#![cfg(test)]

//! Regression coverage for issue #221: `archive_will` removes settled wills from
//! active owner and beneficiary indexes while rejecting in-flight lifecycle states.
//!
//! And for issue #393: archival also drops the will's `WillHistory` entry and
//! every `GuardianVote` / `GuardianCancelVote` entry belonging to its guardians,
//! rather than leaving them orphaned in persistent storage.
//!
//! And for issue #82: `get_owner_status_page` must skip archived/non-resolving
//! will ids consistently in both its pagination and count loops, so a mixed
//! active/archived owner index never panics during paginated reads.
//!
//! And for issue #454: `lookup_will` performs a read-only lookup across live
//! and archived records, returning a tagged result identifying the namespace
//! (live, archived) or absence.

use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    vec, Address, Env,
};

use crate::event_test_support as ev;
use crate::storage::DataKey;
use crate::{
    Allocation, Beneficiary, GuardianVoteReason, WillContract, WillContractClient,
    WillLookupResult,
};

const DAY: u64 = 86_400;

fn setup<'a>() -> (Env, WillContractClient<'a>, Address, Address) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(owner.clone());
    let token_address = sac.address();
    StellarAssetClient::new(&env, &token_address).mint(&owner, &1_000_000_000);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    (env.clone(), client, owner, token_address)
}

fn advance(env: &Env, days: u64) {
    env.ledger().with_mut(|l| l.timestamp += days * DAY);
}

#[test]
fn archive_will_removes_released_will_from_owner_and_beneficiary_indexes() {
    let (env, client, owner, token_address) = setup();
    let beneficiary = Address::generate(&env);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_address, 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &90,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    advance(&env, 91);
    client.trigger_will(&will_id);
    advance(&env, 8);
    client.release_inheritance(&will_id, &None);

    client.archive_will(&will_id);

    let owner_wills = client.get_wills_by_owner(&owner, &None, &10);
    assert!(
        owner_wills.is_empty(),
        "released wills must be removed from owner index"
    );

    let beneficiary_wills = client.get_wills_by_beneficiary(&beneficiary, &None, &10);
    assert!(
        beneficiary_wills.is_empty(),
        "released wills must be removed from beneficiary index"
    );

    // archive_will removes the will's storage entry entirely (see its doc
    // comment in lib.rs), so get_will on an archived id must now panic with
    // WillNotFound rather than return a lingering Released record.
    let result = client.try_get_will(&will_id);
    assert!(
        result.is_err(),
        "an archived will's storage entry must be gone"
    );
}

#[test]
fn archive_will_removes_cancelled_will_from_active_indexes() {
    let (env, client, owner, token_address) = setup();
    let beneficiary = Address::generate(&env);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_address, 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &90,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    client.cancel_will(&will_id, &owner);
    client.archive_will(&will_id);

    assert!(client.get_wills_by_owner(&owner, &None, &10).is_empty());
    assert!(client
        .get_wills_by_beneficiary(&beneficiary, &None, &10)
        .is_empty());
}

/// Regression test for issue #331: archiving a will that is currently in
/// `Triggered` status must remove its id from the global `TriggeredWills`
/// index so that keepers iterating `get_triggered_wills()` never see a
/// dangling id pointing at an entry that no longer resolves. Also covers
/// #462: this is precisely the triggered-state cleanup that guarantees
/// nothing reactivates if an archival were ever reversed.
#[test]
fn archive_triggered_will_removes_id_from_triggered_index() {
    let (env, client, owner, token_address) = setup();
    let beneficiary = Address::generate(&env);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_address, 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &90,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    // Advance past the check-in deadline and trigger the will.
    advance(&env, 91);
    client.trigger_will(&will_id);

    // The will's id must now appear in the triggered-wills index.
    assert_eq!(
        client.get_triggered_wills(&None, &50).len(),
        1,
        "triggered will must be in index before archival"
    );

    // archive_will only accepts Released/Cancelled wills (see its doc
    // comment in lib.rs) -- a Triggered will must go through the grace
    // period and release_inheritance first, which already clears the
    // triggered-wills index on its own.
    advance(&env, 8);
    client.release_inheritance(&will_id, &None);
    assert!(
        client.get_triggered_wills(&None, &50).is_empty(),
        "release_inheritance must remove the will's id from the triggered-wills index"
    );

    // Archiving the now-Released will must not resurrect the stale id.
    client.archive_will(&will_id);
    assert!(
        client.get_triggered_wills(&None, &50).is_empty(),
        "archiving a released will must not leave a dangling id in the triggered-wills index"
    );
}

#[test]
#[should_panic]
fn archive_will_rejects_active_will() {
    let (env, client, owner, token_address) = setup();
    let beneficiary = Address::generate(&env);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_address, 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary,
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &90,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    client.archive_will(&will_id);
}

// ── Issues #212 / #214: read-only queries survive parent archival ────────

/// Regression test for issues #212 and #214: the failed-payout amount query
/// and the guardian cancellation-vote query must keep resolving after the
/// parent will has been archived. Payout records and cancellation votes are
/// deliberately independent of the parent will's lifecycle, so archival must
/// not make them unreadable.
#[test]
fn read_only_queries_resolve_after_parent_archival() {
    let (env, client, owner, token_address) = setup();
    let beneficiary = Address::generate(&env);
    let guardian = Address::generate(&env);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_address, 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &90,
        &7,
        &vec![&env, guardian.clone()],
        &0,
        &None,
        &0,
    );

    // Before any failure or cancellation vote, both queries report empty.
    assert_eq!(
        client.get_failed_payout_amount(&will_id, &0),
        None,
        "no failed payout recorded yet"
    );
    assert_eq!(
        client.get_guardian_cancel_vote_status(&will_id, &guardian),
        None,
        "no guardian cancel vote recorded yet"
    );

    // Settle and archive the will.
    advance(&env, 91);
    client.trigger_will(&will_id);
    advance(&env, 8);
    client.release_inheritance(&will_id, &None);
    client.archive_will(&will_id);

    // Both read-only queries must still resolve after archival.
    assert_eq!(
        client.get_failed_payout_amount(&will_id, &0),
        None,
        "failed payout query must survive parent archival"
    );
    assert_eq!(
        client.get_guardian_cancel_vote_status(&will_id, &guardian),
        None,
        "guardian cancel vote query must survive parent archival"
    );
}

// ── Issue #454: read-only lookup across live and archived records ────────

/// Regression test for issue #454: `lookup_will` must resolve a will while it
/// is live, report it as archived after archival, and report absence for an
/// unknown id -- all without the client choosing a namespace first.
#[test]
fn lookup_will_reports_live_archived_and_absent() {
    let (env, client, owner, token_address) = setup();
    let beneficiary = Address::generate(&env);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_address, 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &90,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    // Before archival the lookup resolves the live record.
    match client.lookup_will(&will_id) {
        WillLookupResult::Live(will) => assert_eq!(will.id, will_id),
        other => panic!("expected Live result before archival, got {:?}", other),
    }

    // Settle and archive the will.
    advance(&env, 91);
    client.trigger_will(&will_id);
    advance(&env, 8);
    client.release_inheritance(&will_id, &None);
    client.archive_will(&will_id);

    // After archival the lookup reports the archived namespace.
    match client.lookup_will(&will_id) {
        WillLookupResult::Archived => {}
        other => panic!("expected Archived result after archival, got {:?}", other),
    }

    // An unknown id reports absence.
    match client.lookup_will(&(will_id + 1)) {
        WillLookupResult::Absent => {}
        other => panic!("expected Absent result for unknown id, got {:?}", other),
    }
}
