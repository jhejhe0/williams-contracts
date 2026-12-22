#![cfg(test)]

//! Tests for `clone_will` (#216).
//!
//! Covers that a clone copies the source's beneficiaries, guardians and
//! periods, that it gets a fresh id and check-in deadline, and pins the
//! current `active_will_count` behaviour for a clone.

use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    vec, Address, Env,
};

use crate::{Allocation, Beneficiary, WillContract, WillContractClient, WillStatus};

const DAY: u64 = 86_400;

/// Registers the contract and creates a funded source will with two
/// beneficiaries and two guardians. Returns the env, the contract address,
/// the owner, the token address and the source will id.
fn setup() -> (Env, Address, Address, Address, u64) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let token_address = env
        .register_stellar_asset_contract_v2(owner.clone())
        .address();
    StellarAssetClient::new(&env, &token_address).mint(&owner, &10_000_000);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    let source_id = client.create_will(
        &owner,
        &vec![&env, (token_address.clone(), 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: Address::generate(&env),
                allocation: Allocation::Percentage(6_000),
            },
            Beneficiary {
                address: Address::generate(&env),
                allocation: Allocation::Percentage(4_000),
            },
        ],
        &90,
        &14,
        &vec![&env, Address::generate(&env), Address::generate(&env)],
        &2,
        &None,
        &0,
    );

    (env, contract_id, owner, token_address, source_id)
}

#[test]
fn clone_copies_beneficiaries_guardians_and_periods() {
    let (env, contract_id, owner, token_address, source_id) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    let clone_id = client.clone_will(
        &source_id,
        &owner,
        &vec![&env, (token_address, 500_000_i128)],
    );

    let source = client.get_will(&source_id);
    let cloned = client.get_will(&clone_id);

    assert_eq!(cloned.beneficiaries, source.beneficiaries);
    assert_eq!(cloned.guardians, source.guardians);
    assert_eq!(cloned.guardian_threshold, source.guardian_threshold);
    assert_eq!(cloned.checkin_period_days, source.checkin_period_days);
    assert_eq!(cloned.grace_period_days, source.grace_period_days);
    assert_eq!(cloned.keeper_bounty_bps, source.keeper_bounty_bps);
    assert_eq!(cloned.owner, owner);

    // The clone is funded independently of the source: it holds only the
    // tokens supplied to `clone_will`.
    assert_eq!(cloned.balance, 500_000);
    assert_eq!(source.balance, 1_000_000);
}

#[test]
fn clone_gets_a_fresh_id_and_checkin_deadline() {
    let (env, contract_id, owner, token_address, source_id) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    // Let the source's check-in clock run for a while before cloning.
    env.ledger().with_mut(|l| l.timestamp += 30 * DAY);
    let clone_time = env.ledger().timestamp();

    let clone_id = client.clone_will(
        &source_id,
        &owner,
        &vec![&env, (token_address, 500_000_i128)],
    );

    assert_ne!(clone_id, source_id, "a clone must get a fresh id");

    let source = client.get_will(&source_id);
    let cloned = client.get_will(&clone_id);

    assert_eq!(cloned.id, clone_id);
    assert_eq!(
        cloned.last_checkin, clone_time,
        "the clone's check-in clock must start at clone time, not inherit the source's"
    );
    assert_ne!(cloned.last_checkin, source.last_checkin);
    assert_eq!(cloned.status, WillStatus::Active);
    assert_eq!(cloned.trigger_time, None);
    assert_eq!(cloned.confirmation_deadline, None);

    // The clone is reachable from the owner's index alongside the source.
    let mut saw_source = false;
    let mut saw_clone = false;
    for will in client.get_wills_by_owner(&owner, &None, &10).iter() {
        saw_source |= will.id == source_id;
        saw_clone |= will.id == clone_id;
    }
    assert!(
        saw_source,
        "the source will is missing from the owner index"
    );
    assert!(saw_clone, "the cloned will is missing from the owner index");
}

#[test]
fn clone_does_not_yet_increment_active_will_count() {
    let (env, contract_id, owner, token_address, source_id) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    let before = client.get_protocol_stats().active_will_count;

    client.clone_will(
        &source_id,
        &owner,
        &vec![&env, (token_address, 500_000_i128)],
    );

    // #191 landed (see regression_test::issue_191_clone_will_increments_active_count):
    // clone_will now correctly increments active_will_count for the new will.
    assert_eq!(
        client.get_protocol_stats().active_will_count,
        before + 1,
        "clone_will must increment active_will_count (#191)"
    );
}

// --- Tests for issue #210 ---

#[test]
fn clone_clears_a_bounty_token_it_does_not_hold() {
    let (env, contract_id, owner, token_address, source_id) = setup();
    let client = WillContractClient::new(&env, &contract_id);
    client.set_keeper_bounty_token(&source_id, &owner, &Some(token_address.clone()));

    // Clone funded with a different token: the targeted bounty from the
    // source is no longer held and must not be copied.
    let other = env
        .register_stellar_asset_contract_v2(owner.clone())
        .address();
    StellarAssetClient::new(&env, &other).mint(&owner, 1_000_000);
    let clone_id = client.clone_will(
        &source_id,
        &owner,
        &vec![&env, (other.clone(), 500_000_i128)],
    );
    assert_eq!(client.get_will(&clone_id).keeper_bounty_token, None);
}

#[test]
fn clone_keeps_a_bounty_token_it_still_holds() {
    let (env, contract_id, owner, token_address, source_id) = setup();
    let client = WillContractClient::new(&env, &contract_id);
    client.set_keeper_bounty_token(&source_id, &owner, &Some(token_address.clone()));

    let clone_id = client.clone_will(
        &source_id,
        &owner,
        &vec![&env, (token_address.clone(), 500_000_i128)],
    );
    assert_eq!(
        client.get_will(&clone_id).keeper_bounty_token,
        Some(token_address)
    );
}

// --- Tests for issue #53 ---

#[test]
fn clone_will_rejects_triggered_source() {
    // #53: a Triggered will must not be clonable; the owner must perform
    // emergency_checkin instead of escaping inactivity detection via clone.
    let (env, contract_id, owner, token_address, source_id) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    // Advance time past the check-in deadline so the will can be triggered.
    env.ledger().with_mut(|l| l.timestamp += 91 * DAY);
    client.trigger_will(&source_id);
    assert_eq!(client.get_will(&source_id).status, WillStatus::Triggered);

    // clone_will must now return WillNotActive.
    use crate::WillError;
    assert_eq!(
        client.try_clone_will(&source_id, &owner, &vec![&env, (token_address, 500_000_i128)]),
        Err(Ok(WillError::WillNotActive.into())),
        "clone_will must reject a Triggered source (#53)"
    );
}

// --- Tests for issue #54 ---

#[test]
fn clone_will_rejects_duplicate_tokens() {
    // #54: passing the same token address twice must fail with DuplicateToken,
    // matching the guard already present in create_will.
    let (env, contract_id, owner, token_address, source_id) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    use crate::WillError;
    assert_eq!(
        client.try_clone_will(
            &source_id,
            &owner,
            &vec![
                &env,
                (token_address.clone(), 300_000_i128),
                (token_address.clone(), 200_000_i128),
            ],
        ),
        Err(Ok(WillError::DuplicateToken.into())),
        "clone_will must reject duplicate tokens (#54)"
    );
}

// --- Tests for issue #450 ---

#[test]
fn clone_delegation_policy_keeps_source_and_child_authorization_independent() {
    let (env, contract_id, owner, token_address, source_id) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    let delegate = Address::generate(&env);
    client.set_delegate(&source_id, &owner, &Some(delegate.clone()));

    // Default clone_will semantics remain compatible: the clone does not
    // inherit the source's delegate, so the source's delegate cannot check in
    // on the child.
    let clone_id = client.clone_will(
        &source_id,
        &owner,
        &vec![&env, (token_address.clone(), 500_000_i128)],
    );
    assert_eq!(client.get_will(&clone_id).delegate, None);

    // Source authorization is unaffected by cloning.
    client.check_in(&source_id, &delegate);
    assert_eq!(client.get_will(&source_id).delegate, Some(delegate.clone()));

    // The source's delegate is not authorized for the child.
    use crate::WillError;
    assert_eq!(
        client.try_check_in(&clone_id, &delegate),
        Err(Ok(WillError::Unauthorized.into())),
        "source delegate must not authorize the child clone (#450)"
    );

    // The owner can independently delegate check-in authority on the child.
    let child_delegate = Address::generate(&env);
    client.set_delegate(&clone_id, &owner, &Some(child_delegate.clone()));
    client.check_in(&clone_id, &child_delegate);
    assert_eq!(
        client.get_will(&clone_id).delegate,
        Some(child_delegate.clone())
    );

    // Child authorization does not leak back to the source.
    assert_eq!(
        client.try_check_in(&source_id, &child_delegate),
        Err(Ok(WillError::Unauthorized.into())),
        "child delegate must not authorize the source will (#450)"
    );
}
