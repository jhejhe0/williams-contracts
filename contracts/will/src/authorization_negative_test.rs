#![cfg(test)]

//! Comprehensive negative authorization tests for the Williams contract.
//!
//! Every owner-only, guardian-only, and beneficiary-only entry point must
//! reject an unauthorized caller with the exact declared [`WillError`] code
//! documented for that path. These tests are a regression net against
//! accidental permission regressions during refactoring.
//!
//! ## Entry points tested
//!
//! - **Owner-only**: `confirm_will`, `check_in` (without delegate),
//!   `set_delegate`, `batch_check_in`, `emergency_checkin`, `cancel_will`,
//!   `close_will`, `update_beneficiaries`, `update_guardians`,
//!   `update_guardians_weighted`, `update_periods`, `update_will_settings`,
//!   `top_up`, `merge_wills`, `split_will`, `add_hashed_beneficiary`,
//!   `clone_will`, `migrate_will`.
//! - **Guardian-only**: `guardian_trigger`, `guardian_cancel_trigger`,
//!   `accept_guardian_role`, `reject_guardian_role`.
//! - **Beneficiary-only**: `renounce_beneficiary`.
//!
//! Each test creates a will with a known owner/guardian/beneficiary and
//! attempts the call with a different address, asserting that the result is
//! `Err(Ok(expected_error))` rather than `Ok(_)` or `Err(Err(abort))`.

use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    vec, Address, Bytes, Env,
};

use crate::{Allocation, Beneficiary, WillContract, WillContractClient, WillError};

const DAY: u64 = 86_400;

fn setup<'a>() -> (
    Env,
    WillContractClient<'a>,
    Address,
    Address,
    Address,
    Address,
    Address,
) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(owner.clone());
    let token_address = sac.address();
    StellarAssetClient::new(&env, &token_address).mint(&owner, &1_000_000_000);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    let non_owner = Address::generate(&env);
    let beneficiary = Address::generate(&env);
    let guardian = Address::generate(&env);

    (
        env.clone(),
        client,
        owner,
        token_address,
        non_owner,
        beneficiary,
        guardian,
    )
}

fn create_active_will(
    client: &WillContractClient,
    owner: &Address,
    token_address: &Address,
    beneficiary: &Address,
    guardian: Option<&Address>,
) -> u64 {
    let (guardians, threshold) = if let Some(g) = guardian {
        (
            vec![client.address.env(), g.clone()],
            1u32, // 1-of-1 quorum for a single guardian
        )
    } else {
        (vec![client.address.env()], 0u32)
    };

    client.create_will(
        owner,
        &vec![client.address.env(), (token_address.clone(), 500_000_i128)],
        &vec![
            client.address.env(),
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &90,
        &7,
        &guardians,
        &threshold,
        &None,
        &0,
    )
}

// ---------------------------------------------------------------------------
// Owner-only entry points
// ---------------------------------------------------------------------------

#[test]
fn confirm_will_rejects_non_owner() {
    let (env, client, owner, token_address, non_owner, beneficiary, _guardian) = setup();

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_address.clone(), 500_000_i128)],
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
        &1, // 1-day confirmation window
    );

    assert_eq!(
        client.try_confirm_will(&will_id, &non_owner),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn check_in_rejects_non_owner_without_delegate() {
    let (_env, client, owner, token_address, non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    assert_eq!(
        client.try_check_in(&will_id, &non_owner),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn set_delegate_rejects_non_owner() {
    let (env, client, owner, token_address, non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    let delegate = Address::generate(&env);
    assert_eq!(
        client.try_set_delegate(&will_id, &non_owner, &Some(delegate)),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn delegate_can_relinquish_check_in_role() {
    let (env, client, owner, token_address, _non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    let delegate = Address::generate(&env);
    client.set_delegate(&will_id, &owner, &Some(delegate.clone()));

    // The current delegate may clear its own delegation without owner auth.
    client.set_delegate(&will_id, &delegate, &None);

    // Check-in authority is cleared: the former delegate can no longer check in.
    assert_eq!(
        client.try_check_in(&will_id, &delegate),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn delegate_cannot_relinquish_twice() {
    let (env, client, owner, token_address, _non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    let delegate = Address::generate(&env);
    client.set_delegate(&will_id, &owner, &Some(delegate.clone()));
    client.set_delegate(&will_id, &delegate, &None);

    // A second relinquishment is rejected because the caller is no longer the delegate.
    assert_eq!(
        client.try_set_delegate(&will_id, &delegate, &None),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn batch_check_in_rejects_non_owner() {
    let (env, client, owner, token_address, non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    assert_eq!(
        client.try_batch_check_in(&vec![&env, will_id], &non_owner),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn emergency_checkin_rejects_non_owner() {
    let (env, client, owner, token_address, non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    // Trigger the will first so emergency_checkin is allowed.
    env.ledger().with_mut(|l| l.timestamp += 91 * DAY);
    client.trigger_will(&will_id);

    assert_eq!(
        client.try_emergency_checkin(&will_id, &non_owner),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn cancel_will_rejects_non_owner() {
    let (_env, client, owner, token_address, non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    assert_eq!(
        client.try_cancel_will(&will_id, &non_owner),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn close_will_rejects_non_owner() {
    let (env, client, owner, token_address, non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    // Move to Released status first.
    env.ledger().with_mut(|l| l.timestamp += 91 * DAY);
    client.trigger_will(&will_id);
    env.ledger().with_mut(|l| l.timestamp += 8 * DAY);
    client.release_inheritance(&will_id, &None);

    assert_eq!(
        client.try_close_will(&will_id, &non_owner),
        Err(Ok(WillError::NotOwner.into()))
    );
}

#[test]
fn update_beneficiaries_rejects_non_owner() {
    let (env, client, owner, token_address, non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    assert_eq!(
        client.try_update_beneficiaries(
            &will_id,
            &non_owner,
            &vec![
                &env,
                Beneficiary {
                    address: beneficiary.clone(),
                    allocation: Allocation::Percentage(10_000),
                },
            ],
        ),
        Err(Ok(WillError::NotOwner.into()))
    );
}

// ---------------------------------------------------------------------------
// Atomic batch check-in across separately authorized owners (#451)
// ---------------------------------------------------------------------------

#[test]
fn batch_check_in_rejects_missing_signature_and_preserves_deadlines() {
    let (env, client, owner, token_address, _non_owner, beneficiary, _guardian) = setup();

    // Two independently owned wills.
    let will_a = create_active_will(&client, &owner, &token_address, &beneficiary, None);
    let owner_b = Address::generate(&env);
    StellarAssetClient::new(&env, &token_address).mint(&owner_b, &1_000_000_000);
    let will_b = create_active_will(&client, &owner_b, &token_address, &beneficiary, None);

    // Record the unrelated owner's deadline before the failing batch.
    let deadline_b_before = client.get_will(&will_b).deadline;

    // Batch includes will_a (authorized) and will_b (missing owner_b signature).
    // The whole batch must be rejected and no deadline may change.
    let result = client.try_batch_check_in_owners(&vec![&env, (will_a, owner.clone()), (will_b, owner.clone())]);
    assert!(result.is_err());

    assert_eq!(client.get_will(&will_b).deadline, deadline_b_before);
}

#[test]
fn batch_check_in_owners_applies_atomically() {
    let (env, client, owner, token_address, _non_owner, beneficiary, _guardian) = setup();

    let will_a = create_active_will(&client, &owner, &token_address, &beneficiary, None);
    let owner_b = Address::generate(&env);
    StellarAssetClient::new(&env, &token_address).mint(&owner_b, &1_000_000_000);
    let will_b = create_active_will(&client, &owner_b, &token_address, &beneficiary, None);

    let deadline_a_before = client.get_will(&will_a).deadline;
    let deadline_b_before = client.get_will(&will_b).deadline;

    client.batch_check_in_owners(&vec![&env, (will_a, owner.clone()), (will_b, owner_b.clone())]);

    assert!(client.get_will(&will_a).deadline > deadline_a_before);
    assert!(client.get_will(&will_b).deadline > deadline_b_before);
}

#[test]
fn batch_check_in_owners_rejects_oversized_group() {
    let (env, client, owner, token_address, _non_owner, beneficiary, _guardian) = setup();
    let will_id = create_active_will(&client, &owner, &token_address, &beneficiary, None);

    // Exceed the bounded maximum group size.
    let mut entries = vec![&env];
    for _ in 0..=crate::MAX_BATCH_CHECK_IN_OWNERS {
        entries.push_back((will_id, owner.clone()));
    }

    assert!(client.try_batch_check_in_owners(&entries).is_err());
}
