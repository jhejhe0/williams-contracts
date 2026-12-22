#![cfg(test)]

//! Tests for `batch_create_wills` (#217).
//!
//! Covers creating several wills in one call, all-or-nothing rejection when a
//! single spec is invalid, and the `BATCH_MAX` boundary.

use soroban_sdk::{
    testutils::{Address as _, Events, Ledger},
    token::StellarAssetClient,
    vec, Address, Env, Vec,
};

use crate::{Allocation, Beneficiary, WillContract, WillContractClient, WillError, WillStatus};

/// One `batch_create_wills` spec: tokens, beneficiaries, check-in period,
/// grace period, guardians, guardian threshold.
#[allow(clippy::type_complexity)]
type WillSpec = (
    Vec<(Address, i128)>,
    Vec<Beneficiary>,
    u64,
    u64,
    Vec<Address>,
    u32,
);

fn setup() -> (Env, Address, Address, Address) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let token_address = env
        .register_stellar_asset_contract_v2(owner.clone())
        .address();
    StellarAssetClient::new(&env, &token_address).mint(&owner, &100_000_000);

    let contract_id = env.register(WillContract, ());

    (env, contract_id, owner, token_address)
}

/// A valid single-beneficiary spec locking `amount` of `token`.
fn spec(env: &Env, token: &Address, amount: i128, percentage_bps: u32) -> WillSpec {
    (
        vec![env, (token.clone(), amount)],
        vec![
            env,
            Beneficiary {
                address: Address::generate(env),
                allocation: Allocation::Percentage(percentage_bps),
            },
        ],
        90,
        7,
        vec![env],
        1,
    )
}

#[test]
fn batch_creates_every_will_in_one_call() {
    let (env, contract_id, owner, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    let specs = vec![
        &env,
        spec(&env, &token, 100_000, 10_000),
        spec(&env, &token, 200_000, 10_000),
        spec(&env, &token, 300_000, 10_000),
    ];

    let ids = client.batch_create_wills(&owner, &specs);

    assert_eq!(ids.len(), 3);
    for i in 0..ids.len() {
        let will = client.get_will(&ids.get_unchecked(i));
        assert_eq!(will.owner, owner);
        assert_eq!(will.status, WillStatus::Active);
        assert_eq!(will.checkin_period_days, 90);
        assert_eq!(will.grace_period_days, 7);
        assert_eq!(will.beneficiaries.len(), 1);
        // Ids are distinct and allocated in order.
        if i > 0 {
            assert!(ids.get_unchecked(i) > ids.get_unchecked(i - 1));
        }
    }

    assert_eq!(client.get_will(&ids.get_unchecked(0)).balance, 100_000);
    assert_eq!(client.get_will(&ids.get_unchecked(1)).balance, 200_000);
    assert_eq!(client.get_will(&ids.get_unchecked(2)).balance, 300_000);
}

#[test]
fn batch_is_rejected_entirely_when_one_spec_is_invalid() {
    let (env, contract_id, owner, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    // The middle spec's percentages exceed 10,000 bps.
    let specs = vec![
        &env,
        spec(&env, &token, 100_000, 10_000),
        spec(&env, &token, 200_000, 10_001),
        spec(&env, &token, 300_000, 10_000),
    ];

    assert_eq!(
        client.try_batch_create_wills(&owner, &specs),
        Err(Ok(WillError::InvalidPercentages.into()))
    );

    // No will from the batch — not even the valid first one — may survive.
    assert_eq!(client.get_wills_by_owner(&owner, &None, &10).len(), 0);
}

#[test]
fn batch_accepts_batch_max_and_rejects_one_more() {
    let (env, contract_id, owner, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    assert_eq!(
        client.try_batch_create_wills(&owner, &Vec::new(&env)),
        Err(Ok(WillError::InvalidCreationBatchSize.into()))
    );

    // BATCH_MAX is 10.
    let mut at_max: Vec<WillSpec> = Vec::new(&env);
    for _ in 0..10 {
        at_max.push_back(spec(&env, &token, 100_000, 10_000));
    }
    assert_eq!(client.batch_create_wills(&owner, &at_max).len(), 10);

    let mut over_max: Vec<WillSpec> = Vec::new(&env);
    for _ in 0..11 {
        over_max.push_back(spec(&env, &token, 100_000, 10_000));
    }
    assert_eq!(
        client.try_batch_create_wills(&owner, &over_max),
        Err(Ok(WillError::InvalidCreationBatchSize.into()))
    );
}

#[test]
fn batch_rejects_a_spec_exceeding_the_beneficiary_cap() {
    let (env, contract_id, owner, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    // MAX_BENEFICIARIES is 10; 11 entries must be rejected.
    let mut beneficiaries: Vec<Beneficiary> = Vec::new(&env);
    for _ in 0..11 {
        beneficiaries.push_back(Beneficiary {
            address: Address::generate(&env),
            allocation: Allocation::Percentage(1_000),
        });
    }
    let specs = vec![
        &env,
        (
            vec![&env, (token, 100_000_i128)],
            beneficiaries,
            90_u64,
            7_u64,
            vec![&env],
            1_u32,
        ),
    ];

    assert_eq!(
        client.try_batch_create_wills(&owner, &specs),
        Err(Ok(WillError::TooManyBeneficiaries.into()))
    );
    assert_eq!(client.get_wills_by_owner(&owner, &None, &10).len(), 0);
}

#[test]
fn batch_create_wills_atomicity_rolls_back_token_transfers() {
    let (env, contract_id, owner, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);
    let token_client = soroban_sdk::token::Client::new(&env, &token);

    let initial_balance = token_client.balance(&owner);

    // Spec 1 is valid (locks 100_000). Spec 2 is invalid (percentage = 10_001 > 10_000).
    let specs = vec![
        &env,
        spec(&env, &token, 100_000, 10_000),
        spec(&env, &token, 200_000, 10_001),
    ];

    let res = client.try_batch_create_wills(&owner, &specs);
    assert!(res.is_err());

    // Owner's token balance must be completely unchanged (first spec's transfer was rolled back)
    assert_eq!(token_client.balance(&owner), initial_balance);
}

#[test]
fn batch_rejects_cumulative_index_capacity_overflow() {
    let (env, contract_id, owner, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    // Fill the owner's index up to one below MAX_WILLS_PER_INDEX using
    // single-will creation so the batch pre-flight is what trips.
    let max = crate::MAX_WILLS_PER_INDEX;
    let mut created = 0u32;
    while created < max - 1 {
        let single = vec![&env, spec(&env, &token, 1_000, 10_000)];
        client.batch_create_wills(&owner, &single);
        created += 1;
    }
    assert_eq!(client.get_wills_by_owner(&owner, &None, &max).len(), max - 1);

    // A batch of 2 would push the cumulative count to max + 1, exceeding the
    // per-index cap. It must abort up front with the capacity error.
    let specs = vec![
        &env,
        spec(&env, &token, 1_000, 10_000),
        spec(&env, &token, 1_000, 10_000),
    ];
    assert_eq!(
        client.try_batch_create_wills(&owner, &specs),
        Err(Ok(WillError::IndexCapacityExceeded.into()))
    );

    // No partial state: the index still holds exactly max - 1 wills.
    assert_eq!(client.get_wills_by_owner(&owner, &None, &max).len(), max - 1);
}

#[test]
fn guardian_count_has_its_own_error() {
    let (env, contract_id, owner, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);
    let mut will_spec = spec(&env, &token, 100_000, 10_000);
    for _ in 0..crate::MAX_GUARDIANS {
        will_spec.4.push_back(Address::generate(&env));
    }
    let id = client
        .batch_create_wills(&owner, &vec![&env, will_spec.clone()])
        .get(0)
        .unwrap();
    will_spec.4.push_back(Address::generate(&env));
    assert_eq!(
        client.try_batch_create_wills(&owner, &vec![&env, will_spec.clone()]),
        Err(Ok(WillError::TooManyGuardians.into()))
    );
    assert_eq!(
        client.try_update_guardians(&id, &owner, &will_spec.4),
        Err(Ok(WillError::TooManyGuardians.into()))
    );
}

/// #476: indexers must be able to reconstruct distinct batches from a single
/// event stream. The correlation rule is: every `batch_created` event carries
/// the ordered list of will IDs it created, and each per-will event
/// (`will_created`) carries the same will ID. Grouping `will_created` events by
/// membership in a `batch_created` ID list therefore reconstructs each batch
/// deterministically, even when several batches are emitted in one transaction.
#[test]
fn batch_correlation_reconstructs_two_batches_from_one_event_stream() {
    let (env, contract_id, owner, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    let batch_a = vec![
        &env,
        spec(&env, &token, 100_000, 10_000),
        spec(&env, &token, 200_000, 10_000),
    ];
    let batch_b = vec![
        &env,
        spec(&env, &token, 300_000, 10_000),
        spec(&env, &token, 400_000, 10_000),
        spec(&env, &token, 500_000, 10_000),
    ];

    let ids_a = client.batch_create_wills(&owner, &batch_a);
    let ids_b = client.batch_create_wills(&owner, &batch_b);

    // The two batches must be disjoint so correlation is unambiguous.
    for a in ids_a.iter() {
        for b in ids_b.iter() {
            assert_ne!(a, b);
        }
    }

    // Reconstruct batches from the emitted event stream: collect every
    // `batch_created` payload's ID list, then attribute each `will_created`
    // event to the batch whose ID list contains it.
    let mut batch_id_lists: Vec<Vec<u64>> = Vec::new(&env);
    let mut created_will_ids: Vec<u64> = Vec::new(&env);

    for event in env.events().all().iter() {
        let (_contract, topics, data) = event;
        let topic0 = topics.get(0).unwrap();
        let topic_name: soroban_sdk::Symbol = topic0.try_into().unwrap();
        if topic_name == soroban_sdk::Symbol::new(&env, "batch_created") {
            let ids: Vec<u64> = data.try_into().unwrap();
            batch_id_lists.push_back(ids);
        } else if topic_name == soroban_sdk::Symbol::new(&env, "will_created") {
            let id: u64 = data.try_into().unwrap();
            created_will_ids.push_back(id);
        }
    }

    assert_eq!(batch_id_lists.len(), 2);
    assert_eq!(created_will_ids.len(), 5);

    // Attribute each created will to exactly one batch via ID membership.
    let mut reconstructed: Vec<Vec<u64>> = Vec::new(&env);
    for batch_ids in batch_id_lists.iter() {
        let mut members: Vec<u64> = Vec::new(&env);
        for will_id in created_will_ids.iter() {
            if batch_ids.contains(will_id) {
                members.push_back(will_id);
            }
        }
        reconstructed.push_back(members);
    }

    assert_eq!(reconstructed.len(), 2);
    assert_eq!(reconstructed.get_unchecked(0).len(), 2);
    assert_eq!(reconstructed.get_unchecked(1).len(), 3);
    assert_eq!(reconstructed.get_unchecked(0), ids_a);
    assert_eq!(reconstructed.get_unchecked(1), ids_b);
}
