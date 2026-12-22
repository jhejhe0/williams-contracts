//! Regression tests for issues #470, #471, #472, and #473.

use crate::event_test_support as ev;
use crate::storage::MAX_WILLS_PER_INDEX;
use crate::{
    Allocation, Beneficiary, IndexUtilization, Will, WillContract, WillContractClient, WillError,
    WillStatus,
};
use soroban_sdk::testutils::{Address as _, Ledger};
use soroban_sdk::token::StellarAssetClient;
use soroban_sdk::xdr::ToXdr;
use soroban_sdk::{symbol_short, vec, Address, Bytes, Env, Vec};

fn setup_env() -> (Env, Address, WillContractClient<'static>) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);
    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);
    (env, contract_id, client)
}

fn create_token(env: &Env, admin: &Address, mint_to: &Address, amount: i128) -> Address {
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    let token_addr = sac.address();
    StellarAssetClient::new(env, &token_addr).mint(mint_to, &amount);
    token_addr
}

fn collect_all_beneficiary_wills(
    client: &WillContractClient,
    beneficiary: &Address,
    page_size: u32,
) -> Vec<Will> {
    let env = &client.env;
    let mut all = Vec::new(env);
    let mut cursor: Option<u64> = None;
    loop {
        let page = client.get_wills_by_beneficiary(beneficiary, &cursor, &page_size);
        let len = page.len();
        if len == 0 {
            break;
        }
        let last_id = page.get(len - 1).unwrap().id;
        for w in page.iter() {
            all.push_back(w);
        }
        if len < page_size {
            break;
        }
        cursor = Some(last_id);
    }
    all
}

/// #470: `get_beneficiary_will_count` matches complete page traversal of
/// `get_wills_by_beneficiary` across creation, replacement, renunciation,
/// and terminal transitions.
#[test]
fn test_beneficiary_will_count_matches_page_traversal() {
    let (env, _contract_id, client) = setup_env();
    let owner = Address::generate(&env);
    let token = create_token(&env, &owner, &owner, 10_000_000);

    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);
    let b3 = Address::generate(&env);

    assert_eq!(client.get_beneficiary_will_count(&b1), 0);
    assert_eq!(collect_all_beneficiary_wills(&client, &b1, 2).len(), 0);

    // Will 1: b1 (50%), b2 (50%)
    let w1 = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: b1.clone(),
                allocation: Allocation::Percentage(5_000),
            },
            Beneficiary {
                address: b2.clone(),
                allocation: Allocation::Percentage(5_000),
            },
        ],
        &90,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    // Will 2: b1 (50%), b2 (50%)
    let w2 = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: b1.clone(),
                allocation: Allocation::Percentage(5_000),
            },
            Beneficiary {
                address: b2.clone(),
                allocation: Allocation::Percentage(5_000),
            },
        ],
        &90,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    // Will 3: b1 (100%)
    let w3 = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 1_000_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: b1.clone(),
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

    assert_eq!(client.get_beneficiary_will_count(&b1), 3);
    assert_eq!(collect_all_beneficiary_wills(&client, &b1, 2).len(), 3);
    assert_eq!(client.get_beneficiary_will_count(&b2), 2);
    assert_eq!(collect_all_beneficiary_wills(&client, &b2, 1).len(), 2);

    // 1. Replacement: on w1, replace b1 with b3.
    client.update_beneficiaries(
        &w1,
        &owner,
        &vec![
            &env,
            Beneficiary {
                address: b3.clone(),
                allocation: Allocation::Percentage(5_000),
            },
            Beneficiary {
                address: b2.clone(),
                allocation: Allocation::Percentage(5_000),
            },
        ],
    );
    assert_eq!(client.get_beneficiary_will_count(&b1), 2);
    assert_eq!(collect_all_beneficiary_wills(&client, &b1, 2).len(), 2);
    assert_eq!(client.get_beneficiary_will_count(&b3), 1);
    assert_eq!(collect_all_beneficiary_wills(&client, &b3, 2).len(), 1);

    // 2. Renunciation: b1 renounces from w2.
    client.renounce_beneficiary(&w2, &b1);
    assert_eq!(client.get_beneficiary_will_count(&b1), 1);
    assert_eq!(collect_all_beneficiary_wills(&client, &b1, 2).len(), 1);

    // 3. Terminal transition: cancel w3.
    client.cancel_will(&w3, &owner);
    assert_eq!(client.get_beneficiary_will_count(&b1), 0);
    assert_eq!(collect_all_beneficiary_wills(&client, &b1, 2).len(), 0);

    // Terminal transition via release_inheritance on w2 (b2 is still on w2).
    env.ledger().set_timestamp(1_700_000_000 + 91 * 86_400);
    client.trigger_will(&w2);
    env.ledger()
        .set_timestamp(1_700_000_000 + (91 + 8) * 86_400);
    client.release_inheritance(&w2);
    assert_eq!(client.get_beneficiary_will_count(&b2), 1);
    assert_eq!(collect_all_beneficiary_wills(&client, &b2, 2).len(), 1);
}

/// #471: `get_owner_index_utilization` and `get_beneficiary_index_util`
/// report `used`, `available`, and `capacity`, matching admission at capacity.
#[test]
fn test_index_utilization_matches_admission_at_capacity() {
    let (env, _contract_id, client) = setup_env();
    let owner1 = Address::generate(&env);
    let owner2 = Address::generate(&env);
    let token = create_token(&env, &owner1, &owner1, 100_000_000);
    StellarAssetClient::new(&env, &token).mint(&owner2, &100_000_000);

    let ben1 = Address::generate(&env);
    let ben_shared = Address::generate(&env);

    assert_eq!(
        client.get_owner_index_utilization(&owner1),
        IndexUtilization {
            used: 0,
            available: MAX_WILLS_PER_INDEX,
            capacity: MAX_WILLS_PER_INDEX,
        }
    );
    assert_eq!(
        client.get_beneficiary_index_util(&ben_shared),
        IndexUtilization {
            used: 0,
            available: MAX_WILLS_PER_INDEX,
            capacity: MAX_WILLS_PER_INDEX,
        }
    );

    // Fill owner1's index up to capacity (using distinct beneficiaries so ben1 doesn't cap first).
    for i in 0..MAX_WILLS_PER_INDEX {
        let b = if i == 0 {
            ben1.clone()
        } else {
            Address::generate(&env)
        };
        client.create_will(
            &owner1,
            &vec![&env, (token.clone(), 1_000_i128)],
            &vec![
                &env,
                Beneficiary {
                    address: b,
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

        let util = client.get_owner_index_utilization(&owner1);
        assert_eq!(util.used, i + 1);
        assert_eq!(util.available, MAX_WILLS_PER_INDEX - (i + 1));
        assert_eq!(util.capacity, MAX_WILLS_PER_INDEX);
    }

    // At owner capacity (available == 0), admission must fail with TooManyWills.
    assert_eq!(client.get_owner_index_utilization(&owner1).available, 0);
    let res = client.try_create_will(
        &owner1,
        &vec![&env, (token.clone(), 1_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: Address::generate(&env),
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
    assert_eq!(res, Err(Ok(WillError::TooManyWills)));

    // Now fill ben_shared's index up to capacity using fresh owners.
    for i in 0..MAX_WILLS_PER_INDEX {
        let fresh_owner = Address::generate(&env);
        StellarAssetClient::new(&env, &token).mint(&fresh_owner, &10_000);
        client.create_will(
            &fresh_owner,
            &vec![&env, (token.clone(), 1_000_i128)],
            &vec![
                &env,
                Beneficiary {
                    address: ben_shared.clone(),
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
        let util = client.get_beneficiary_index_util(&ben_shared);
        assert_eq!(util.used, i + 1);
        assert_eq!(util.available, MAX_WILLS_PER_INDEX - (i + 1));
    }

    // At beneficiary capacity (available == 0), admission for owner2 (who has plenty of owner slots)
    // must still fail with TooManyWills.
    assert!(client.get_owner_index_utilization(&owner2).available > 0);
    assert_eq!(client.get_beneficiary_index_util(&ben_shared).available, 0);
    let res = client.try_create_will(
        &owner2,
        &vec![&env, (token.clone(), 1_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: ben_shared.clone(),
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
    assert_eq!(res, Err(Ok(WillError::TooManyWills)));
}

/// #472: `get_will_history_headers_page` returns compact `(seq, from_status, to_status)`
/// headers whose sequence and status fields match `get_will_history` across pagination.
#[test]
fn test_history_headers_page_matches_full_history() {
    let (env, _contract_id, client) = setup_env();
    let owner = Address::generate(&env);
    let beneficiary = Address::generate(&env);
    let token = create_token(&env, &owner, &owner, 1_000_000);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 1_000_000_i128)],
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

    // Transition 2: check_in (Active -> Active)
    env.ledger().set_timestamp(1_700_000_000 + 10 * 86_400);
    client.check_in(&will_id, &owner);

    // Transition 3: trigger_will (Active -> Triggered)
    env.ledger().set_timestamp(1_700_000_000 + 101 * 86_400);
    client.trigger_will(&will_id);

    // Transition 4: emergency_checkin (Triggered -> Active)
    client.emergency_checkin(&will_id, &owner);

    // Transition 5: trigger_will again (Active -> Triggered)
    env.ledger().set_timestamp(1_700_000_000 + 200 * 86_400);
    client.trigger_will(&will_id);

    // Transition 6: release_inheritance (Triggered -> Released)
    env.ledger().set_timestamp(1_700_000_000 + 210 * 86_400);
    client.release_inheritance(&will_id);

    let full_history = client.get_will_history(&will_id);
    assert!(full_history.len() >= 5);

    // Page through compact headers with limit=2.
    let mut collected = Vec::new(&env);
    let mut cursor: Option<u64> = None;
    loop {
        let page = client.get_will_history_headers_page(&will_id, &cursor, &2);
        let len = page.len();
        if len == 0 {
            break;
        }
        let last_seq = page.get(len - 1).unwrap().seq;
        for h in page.iter() {
            collected.push_back(h);
        }
        if len < 2 {
            break;
        }
        cursor = Some(last_seq);
    }

    assert_eq!(collected.len(), full_history.len());
    for i in 0..full_history.len() {
        let full = full_history.get(i).unwrap();
        let hdr = collected.get(i).unwrap();
        assert_eq!(hdr.seq, full.seq);
        assert_eq!(hdr.from_status, full.from_status);
        assert_eq!(hdr.to_status, full.to_status);
    }
    // Sanity check terminal transition
    assert_eq!(
        collected.get(collected.len() - 1).unwrap().to_status,
        WillStatus::Released
    );
}

/// #473: `hashed_claimed` emits token-qualified amounts, allowing a two-token
/// claim to be reconstructed purely from event data.
#[test]
fn test_hashed_claimed_event_reconstructs_two_token_claim() {
    let (env, _contract_id, client) = setup_env();
    let owner = Address::generate(&env);
    let visible_ben = Address::generate(&env);
    let claimant = Address::generate(&env);

    let token_a = create_token(&env, &owner, &owner, 1_000_000);
    let token_b = create_token(&env, &owner, &owner, 2_000_000);

    // 50% visible beneficiary, 50% hashed beneficiary.
    let will_id = client.create_will(
        &owner,
        &vec![
            &env,
            (token_a.clone(), 1_000_000_i128),
            (token_b.clone(), 2_000_000_i128),
        ],
        &vec![
            &env,
            Beneficiary {
                address: visible_ben,
                allocation: Allocation::Percentage(5_000),
            },
        ],
        &90,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    // Build pre-image: sha256(xdr(claimant)) || 32-byte salt
    let addr_xdr = claimant.clone().to_xdr(&env);
    let addr_fp = env.crypto().sha256(&addr_xdr).to_bytes();
    let mut preimage = Bytes::new(&env);
    preimage.append(&Bytes::from_slice(&env, &addr_fp.to_array()));
    preimage.append(&Bytes::from_slice(&env, &[0x42u8; 32]));
    let commitment = Bytes::from_slice(&env, &env.crypto().sha256(&preimage).to_bytes().to_array());

    client.add_hashed_beneficiary(&will_id, &owner, &commitment, &5_000);

    // Trigger and release.
    env.ledger().set_timestamp(1_700_000_000 + 91 * 86_400);
    client.trigger_will(&will_id);
    env.ledger()
        .set_timestamp(1_700_000_000 + (91 + 8) * 86_400);
    client.release_inheritance(&will_id);

    // Claim hashed share across both tokens.
    client.reveal_and_claim(&will_id, &preimage, &claimant);

    // Reconstruct the two-token claim from `hclaim` events.
    let mut reconstructed_a: Option<i128> = None;
    let mut reconstructed_b: Option<i128> = None;
    let mut hclaim_count = 0u32;

    for event in env.events().all().events().iter() {
        let topics = ev::topics_vec(event);
        if topics.len() >= 2
            && ev::symbol_from(&topics[0], &env) == Some(symbol_short!("hclaim"))
            && ev::u64_from(&topics[1]) == Some(will_id)
        {
            hclaim_count += 1;
            let data = ev::data_vec(event).expect("hclaim data is a tuple");
            assert_eq!(data.len(), 3);
            let ev_token = ev::address_from(&data[0], &env).expect("token address");
            let ev_claimant = ev::address_from(&data[1], &env).expect("claimant address");
            let ev_amount = ev::i128_from(&data[2]).expect("claimed amount");
            assert_eq!(ev_claimant, claimant);

            if ev_token == token_a {
                reconstructed_a = Some(ev_amount);
            } else if ev_token == token_b {
                reconstructed_b = Some(ev_amount);
            } else {
                panic!("unexpected token in hclaim event");
            }
        }
    }

    assert_eq!(hclaim_count, 2);
    assert_eq!(reconstructed_a, Some(500_000_i128));
    assert_eq!(reconstructed_b, Some(1_000_000_i128));
}
