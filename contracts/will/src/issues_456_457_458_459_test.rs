#![cfg(test)]

//! Regression tests for issues #456, #457, #458, and #459:
//! - #456: `batch_renew_rent` bounded multi-estate rent renewal
//! - #457: `update_periods_with_deadline` expiring period-change instruction
//! - #458: `update_guardians_weighted_cas` compare-and-set guardian replacement
//! - #459: `get_will_ids_by_beneficiaries` bulk deduplicated beneficiary discovery

use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    token::StellarAssetClient,
    vec,
    xdr::ToXdr,
    Address, Bytes, BytesN, Env, Vec,
};

use crate::{
    storage::MAX_PAGE_SIZE, Allocation, Beneficiary, GuardianConsent, GuardianSpec,
    RentRenewalKind, RentRenewalRequest, WillContract, WillContractClient, WillError, WillStatus,
    BATCH_MAX,
};

const DAY: u64 = 86_400;

fn setup() -> (Env, WillContractClient<'static>, Address, Address) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(owner.clone());
    let token = sac.address();
    StellarAssetClient::new(&env, &token).mint(&owner, &100_000_000_000);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    (env, client, owner, token)
}

fn create_basic_will(
    env: &Env,
    client: &WillContractClient,
    owner: &Address,
    token: &Address,
    beneficiaries: &[(Address, u32)],
    guardians: &[(Address, u32)],
) -> u64 {
    let mut b_vec: Vec<Beneficiary> = Vec::new(env);
    for (addr, bp) in beneficiaries {
        b_vec.push_back(Beneficiary {
            address: addr.clone(),
            allocation: Allocation::Percentage(*bp),
        });
    }
    let mut g_vec: Vec<Address> = Vec::new(env);
    for (addr, _) in guardians {
        g_vec.push_back(addr.clone());
    }
    client.create_will(
        owner,
        &vec![env, (token.clone(), 1_000_000)],
        &b_vec,
        &30,
        &7,
        &g_vec,
        &1,
        &None,
        &0,
    )
}

fn make_commitment(env: &Env, beneficiary: &Address, salt_byte: u8) -> (BytesN<32>, Bytes) {
    let addr_digest = env.crypto().sha256(&beneficiary.clone().to_xdr(env));
    let mut preimage = Bytes::new(env);
    preimage.append(&addr_digest.to_bytes().into());
    let salt = [salt_byte; 32];
    preimage.extend_from_array(&salt);
    let commitment: BytesN<32> = env.crypto().sha256(&preimage).into();
    (commitment, preimage)
}

// ---------------------------------------------------------------------------
// Issue #456: batch_renew_rent
// ---------------------------------------------------------------------------

#[test]
fn test_456_batch_renew_rent_mixed_batch_with_missing_and_discharged() {
    let (env, client, owner, token) = setup();
    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);

    // 1. Archived will: create, cancel, and archive.
    let archived_id =
        create_basic_will(&env, &client, &owner, &token, &[(b1.clone(), 10_000)], &[]);
    client.cancel_will(&archived_id, &owner);
    client.archive_will(&archived_id);

    // 2. Released will with unclaimed hashed reserve.
    let reserve_id = create_basic_will(&env, &client, &owner, &token, &[(b1.clone(), 5_000)], &[]);
    let hashed_recipient = Address::generate(&env);
    let (commitment, _preimage) = make_commitment(&env, &hashed_recipient, 7);
    client.add_hashed_beneficiary(&reserve_id, &owner, &commitment.into(), &5_000);
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + 31 * DAY);
    client.trigger_will(&reserve_id);
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + 8 * DAY);
    client.release_inheritance(&reserve_id);

    // 3. Discharged Released will (all hashed reserves claimed).
    let discharged_id =
        create_basic_will(&env, &client, &owner, &token, &[(b2.clone(), 5_000)], &[]);
    let (c2, preimage2) = make_commitment(&env, &b2, 9);
    client.add_hashed_beneficiary(&discharged_id, &owner, &c2.into(), &5_000);
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + 31 * DAY);
    client.trigger_will(&discharged_id);
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + 8 * DAY);
    client.release_inheritance(&discharged_id);
    client.reveal_and_claim(&discharged_id, &b2, &preimage2);

    // 4. Active will (not Released).
    let active_id = create_basic_will(&env, &client, &owner, &token, &[(b1.clone(), 10_000)], &[]);

    let missing_id = 99_999_u64;

    let requests = vec![
        &env,
        RentRenewalRequest {
            will_id: archived_id,
            kind: RentRenewalKind::ArchivedWill,
        },
        RentRenewalRequest {
            will_id: missing_id,
            kind: RentRenewalKind::ArchivedWill,
        },
        RentRenewalRequest {
            will_id: reserve_id,
            kind: RentRenewalKind::ReleasedReserve,
        },
        RentRenewalRequest {
            will_id: discharged_id,
            kind: RentRenewalKind::ReleasedReserve,
        },
        RentRenewalRequest {
            will_id: active_id,
            kind: RentRenewalKind::ReleasedReserve,
        },
        RentRenewalRequest {
            will_id: missing_id,
            kind: RentRenewalKind::ReleasedReserve,
        },
    ];

    let renewed = client.batch_renew_rent(&requests);
    assert_eq!(renewed.len(), 2);
    assert_eq!(
        renewed.get(0).unwrap(),
        RentRenewalRequest {
            will_id: archived_id,
            kind: RentRenewalKind::ArchivedWill,
        }
    );
    assert_eq!(
        renewed.get(1).unwrap(),
        RentRenewalRequest {
            will_id: reserve_id,
            kind: RentRenewalKind::ReleasedReserve,
        }
    );

    // Empty batch returns empty result.
    let empty: Vec<RentRenewalRequest> = Vec::new(&env);
    assert_eq!(client.batch_renew_rent(&empty).len(), 0);
}

#[test]
fn test_456_batch_renew_rent_rejects_oversized_batch() {
    let (env, client, _owner, _token) = setup();
    let mut requests = Vec::new(&env);
    for i in 0..=BATCH_MAX {
        requests.push_back(RentRenewalRequest {
            will_id: i as u64,
            kind: RentRenewalKind::ArchivedWill,
        });
    }
    let res = client.try_batch_renew_rent(&requests);
    assert_eq!(res, Err(Ok(WillError::BatchTooLarge)));
}

// ---------------------------------------------------------------------------
// Issue #457: update_periods_with_deadline
// ---------------------------------------------------------------------------

#[test]
fn test_457_stale_instruction_cannot_change_inactivity_cutoff() {
    let (env, client, owner, token) = setup();
    let b1 = Address::generate(&env);
    let will_id = create_basic_will(&env, &client, &owner, &token, &[(b1, 10_000)], &[]);

    let initial_will = client.get_will(&will_id);
    let initial_cutoff = initial_will.last_checkin + initial_will.checkin_period_days * DAY;

    // Advance time past the instruction's deadline.
    let deadline = env.ledger().timestamp() + 100;
    env.ledger().set_timestamp(deadline + 1);

    let res =
        client.try_update_periods_with_deadline(&will_id, &owner, &Some(60), &Some(14), &deadline);
    assert_eq!(res, Err(Ok(WillError::InstructionExpired)));

    // Verify neither periods nor last_checkin (and thus the inactivity cutoff) changed.
    let after_stale = client.get_will(&will_id);
    assert_eq!(
        after_stale.checkin_period_days,
        initial_will.checkin_period_days
    );
    assert_eq!(
        after_stale.grace_period_days,
        initial_will.grace_period_days
    );
    assert_eq!(after_stale.last_checkin, initial_will.last_checkin);
    assert_eq!(
        after_stale.last_checkin + after_stale.checkin_period_days * DAY,
        initial_cutoff
    );

    // A fresh instruction (at or before deadline) succeeds and updates the cutoff.
    let fresh_deadline = env.ledger().timestamp();
    client.update_periods_with_deadline(&will_id, &owner, &Some(60), &Some(14), &fresh_deadline);
    let updated = client.get_will(&will_id);
    assert_eq!(updated.checkin_period_days, 60);
    assert_eq!(updated.grace_period_days, 14);
    assert_eq!(updated.last_checkin, fresh_deadline);
}

// ---------------------------------------------------------------------------
// Issue #458: update_guardians_weighted_cas
// ---------------------------------------------------------------------------

#[test]
fn test_458_cas_rejects_stale_edit_without_resetting_consent_or_cooldown() {
    let (env, client, owner, token) = setup();
    let b1 = Address::generate(&env);
    let g1 = Address::generate(&env);
    let g2 = Address::generate(&env);
    let g3 = Address::generate(&env);

    let will_id = create_basic_will(
        &env,
        &client,
        &owner,
        &token,
        &[(b1, 10_000)],
        &[(g1.clone(), 1), (g2.clone(), 1)],
    );

    // Device A reads the initial digest.
    let stale_digest = client.get_guardian_config_digest(&will_id);

    // Advance time, then Device B performs a CAS update.
    env.ledger().set_timestamp(env.ledger().timestamp() + 500);
    let device_b_list = vec![
        &env,
        GuardianSpec {
            address: g1.clone(),
            weight: 2,
        },
        GuardianSpec {
            address: g2.clone(),
            weight: 1,
        },
    ];
    let current_digest = client.update_guardians_weighted_cas(
        &will_id,
        &owner,
        &device_b_list,
        &Some(2),
        &stale_digest,
    );
    assert_ne!(current_digest, stale_digest);

    // Guardian g1 accepts their role; record cooldown timestamp.
    client.accept_guardian_role(&will_id, &g1);
    let before_stale = client.get_will(&will_id);
    let cooldown_ts = before_stale.guardian_list_updated_at;
    assert_eq!(
        before_stale.guardians.get(0).unwrap().consent,
        GuardianConsent::Accepted
    );

    // Advance time again and have Device A submit its stale edit using stale_digest.
    env.ledger().set_timestamp(env.ledger().timestamp() + 500);
    let device_a_list = vec![
        &env,
        GuardianSpec {
            address: g1.clone(),
            weight: 1,
        },
        GuardianSpec {
            address: g3.clone(),
            weight: 1,
        },
    ];
    let res = client.try_update_guardians_weighted_cas(
        &will_id,
        &owner,
        &device_a_list,
        &Some(1),
        &stale_digest,
    );
    assert_eq!(res, Err(Ok(WillError::GuardianConfigMismatch)));

    // Consent and cooldown must be completely untouched.
    let after_stale = client.get_will(&will_id);
    assert_eq!(after_stale.guardians, before_stale.guardians);
    assert_eq!(after_stale.guardian_threshold, 2);
    assert_eq!(after_stale.guardian_list_updated_at, cooldown_ts);
    assert_eq!(
        after_stale.guardians.get(0).unwrap().consent,
        GuardianConsent::Accepted
    );
    assert_eq!(client.get_guardian_config_digest(&will_id), current_digest);
}

// ---------------------------------------------------------------------------
// Issue #459: get_will_ids_by_beneficiaries
// ---------------------------------------------------------------------------

#[test]
fn test_459_bulk_beneficiary_discovery_dedup_empty_and_continuation() {
    let (env, client, owner, token) = setup();
    let addr_a = Address::generate(&env);
    let addr_b = Address::generate(&env);
    let addr_unused = Address::generate(&env);

    // Empty query and unused address return empty results.
    let empty_addrs: Vec<Address> = Vec::new(&env);
    assert_eq!(
        client
            .get_will_ids_by_beneficiaries(&empty_addrs, &None, &10)
            .len(),
        0
    );
    assert_eq!(
        client
            .get_will_ids_by_beneficiaries(&vec![&env, addr_unused.clone()], &None, &10)
            .len(),
        0
    );

    // Will 1: names addr_a only
    let w1 = create_basic_will(
        &env,
        &client,
        &owner,
        &token,
        &[(addr_a.clone(), 10_000)],
        &[],
    );
    // Will 2: names BOTH addr_a and addr_b (rotated receiving addresses on same will)
    let w2 = create_basic_will(
        &env,
        &client,
        &owner,
        &token,
        &[(addr_a.clone(), 5_000), (addr_b.clone(), 5_000)],
        &[],
    );
    // Will 3: names addr_b only
    let w3 = create_basic_will(
        &env,
        &client,
        &owner,
        &token,
        &[(addr_b.clone(), 10_000)],
        &[],
    );
    // Will 4: names addr_a only
    let w4 = create_basic_will(
        &env,
        &client,
        &owner,
        &token,
        &[(addr_a.clone(), 10_000)],
        &[],
    );

    let wallet_addrs = vec![&env, addr_b.clone(), addr_a.clone(), addr_unused];

    // Full query returns deduplicated sorted IDs: [w1, w2, w3, w4].
    let all = client.get_will_ids_by_beneficiaries(&wallet_addrs, &None, &10);
    assert_eq!(all, vec![&env, w1, w2, w3, w4]);

    // Bounded pagination with continuation cursor (page size 2).
    let page1 = client.get_will_ids_by_beneficiaries(&wallet_addrs, &None, &2);
    assert_eq!(page1, vec![&env, w1, w2]);

    let page2 = client.get_will_ids_by_beneficiaries(&wallet_addrs, &Some(w2), &2);
    assert_eq!(page2, vec![&env, w3, w4]);

    let page3 = client.get_will_ids_by_beneficiaries(&wallet_addrs, &Some(w4), &2);
    assert_eq!(page3.len(), 0);

    // Oversized address list is rejected.
    let mut too_many = Vec::new(&env);
    for _ in 0..=MAX_PAGE_SIZE {
        too_many.push_back(Address::generate(&env));
    }
    assert_eq!(
        client.try_get_will_ids_by_beneficiaries(&too_many, &None, &10),
        Err(Ok(WillError::BatchTooLarge))
    );
}
