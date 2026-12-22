#![cfg(test)]

//! Regression tests for issues #460, #461, #462, and #463.

use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    vec, Address, Env, Vec,
};

use crate::storage::{
    self, discovery_owner, get_history, recompute_protocol_stats_chunk_snapshot, DataKey,
};
use crate::{Allocation, Beneficiary, WillContract, WillContractClient, WillError, WillStatus};

fn setup() -> (Env, Address, Address) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let deployer = Address::generate(&env);
    let token_address = env.register_stellar_asset_contract_v2(deployer).address();
    let contract_id = env.register(WillContract, ());

    (env, contract_id, token_address)
}

fn create_one_will(
    env: &Env,
    client: &WillContractClient,
    owner: &Address,
    token: &Address,
) -> u64 {
    StellarAssetClient::new(env, token).mint(owner, &1_000_000);

    client.create_will(
        owner,
        &vec![env, (token.clone(), 100_000_i128)],
        &vec![
            env,
            Beneficiary {
                address: Address::generate(env),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &90,
        &7,
        &vec![env],
        &0,
        &None,
        &0,
    )
}

// ── #460: portfolio alias chains beyond 8 hops ────────────────────────────────

#[test]
fn discovery_owner_resolves_nine_successive_migrations() {
    let (env, contract_id, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    let mut addrs = Vec::new(&env);
    for _ in 0..10 {
        addrs.push_back(Address::generate(&env));
    }
    let first = addrs.get(0).unwrap();
    let last = addrs.get(9).unwrap();

    let id = create_one_will(&env, &client, &first, &token);
    client.confirm_will(&id, &first);

    // Perform 9 successive migrations: a0 -> a1 -> ... -> a9.
    for i in 0..9 {
        let from = addrs.get(i).unwrap();
        let to = addrs.get(i + 1).unwrap();
        client.migrate_owner_portfolio(&from, &to);
    }

    assert_eq!(client.get_discovery_owner(&first), last);

    // A lifecycle write under the original owner must update the 9-hop tip.
    client.cancel_will(&id, &first);
    assert!(client
        .get_wills_by_owner_and_status(&last, &WillStatus::Active, &None, &100)
        .is_empty());
    assert_eq!(
        client
            .get_wills_by_owner_and_status(&last, &WillStatus::Cancelled, &None, &100)
            .len(),
        1
    );
}

#[test]
fn discovery_owner_stops_safely_on_alias_cycle() {
    let (env, contract_id, _token) = setup();
    let a = Address::generate(&env);
    let b = Address::generate(&env);

    env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .set(&DataKey::OwnerDiscoveryAlias(a.clone()), &b);
        env.storage()
            .persistent()
            .set(&DataKey::OwnerDiscoveryAlias(b.clone()), &a);

        let resolved = discovery_owner(&env, &a);
        assert_eq!(resolved, b);
    });
}

// ── #461: explicit read-only canonical discovery address query ────────────────

#[test]
fn get_discovery_owner_handles_unmigrated_migrated_and_unrelated() {
    let (env, contract_id, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);

    let unmigrated = Address::generate(&env);
    let migrated_from = Address::generate(&env);
    let migrated_mid = Address::generate(&env);
    let migrated_to = Address::generate(&env);
    let unrelated = Address::generate(&env);

    let id1 = create_one_will(&env, &client, &unmigrated, &token);
    client.confirm_will(&id1, &unmigrated);

    let id2 = create_one_will(&env, &client, &migrated_from, &token);
    client.confirm_will(&id2, &migrated_from);
    client.migrate_owner_portfolio(&migrated_from, &migrated_mid);
    client.migrate_owner_portfolio(&migrated_mid, &migrated_to);

    assert_eq!(client.get_discovery_owner(&unmigrated), unmigrated);
    assert_eq!(client.get_discovery_owner(&migrated_from), migrated_to);
    assert_eq!(client.get_discovery_owner(&migrated_mid), migrated_to);
    assert_eq!(client.get_discovery_owner(&unrelated), unrelated);
}

// ── #462: stable snapshot boundary for paginated statistics scans ─────────────

#[test]
fn recompute_protocol_stats_chunk_snapshot_detects_intervening_mutations() {
    let (env, contract_id, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);
    let owner = Address::generate(&env);

    for _ in 0..4 {
        let id = create_one_will(&env, &client, &owner, &token);
        client.confirm_will(&id, &owner);
    }

    // Consistent scan across two chunks with no intervening mutations.
    env.as_contract(&contract_id, || {
        let c1 = recompute_protocol_stats_chunk_snapshot(&env, 1, 2).unwrap();
        let c2 = recompute_protocol_stats_chunk_snapshot(&env, c1.next_id, 2).unwrap();
        assert!(!c1.is_complete);
        assert!(c2.is_complete);
        assert_eq!(c1.last_id, 4);
        assert_eq!(c1.last_id, c2.last_id);
        assert_eq!(c1.stats_epoch, c2.stats_epoch);
        assert_eq!(c1.stats.active_will_count + c2.stats.active_will_count, 4);
    });

    // Intervening will creation changes both `last_id` and `stats_epoch`.
    let c1 = env.as_contract(&contract_id, || {
        recompute_protocol_stats_chunk_snapshot(&env, 1, 2).unwrap()
    });
    let new_id = create_one_will(&env, &client, &owner, &token);
    client.confirm_will(&new_id, &owner);
    let c2_after_create = env.as_contract(&contract_id, || {
        recompute_protocol_stats_chunk_snapshot(&env, c1.next_id, 2).unwrap()
    });
    assert_ne!(c1.last_id, c2_after_create.last_id);
    assert_ne!(c1.stats_epoch, c2_after_create.stats_epoch);

    // Intervening mutation of an already-scanned will leaves `last_id` unchanged
    // but advances `stats_epoch`, so the client still detects the mutation.
    let c1_before_cancel = env.as_contract(&contract_id, || {
        recompute_protocol_stats_chunk_snapshot(&env, 1, 2).unwrap()
    });
    client.cancel_will(&1, &owner);
    let c2_after_cancel = env.as_contract(&contract_id, || {
        recompute_protocol_stats_chunk_snapshot(&env, c1_before_cancel.next_id, 2).unwrap()
    });
    assert_eq!(c1_before_cancel.last_id, c2_after_cancel.last_id);
    assert_ne!(c1_before_cancel.stats_epoch, c2_after_cancel.stats_epoch);
}

// ── #463: fail explicitly on exhausted history sequence space ─────────────────

#[test]
fn append_history_fails_explicitly_when_seq_exhausted_and_preserves_history() {
    let (env, contract_id, token) = setup();
    let client = WillContractClient::new(&env, &contract_id);
    let owner = Address::generate(&env);

    let will_id = create_one_will(&env, &client, &owner, &token);

    let history_before = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .set(&DataKey::WillHistorySeq(will_id), &u64::MAX);
        get_history(&env, will_id)
    });
    assert_eq!(history_before.len(), 1);

    let err = client
        .try_confirm_will(&will_id, &owner)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, WillError::ArithmeticOverflow);

    env.as_contract(&contract_id, || {
        let history_after = get_history(&env, will_id);
        assert_eq!(history_after, history_before);
        let seq_after: u64 = env
            .storage()
            .persistent()
            .get(&DataKey::WillHistorySeq(will_id))
            .unwrap();
        assert_eq!(seq_after, u64::MAX);
    });
}
