#![cfg(test)]

use soroban_sdk::{
    testutils::{Address as _, Ledger, MockAuth, MockAuthInvoke},
    token::{Client as TokenClient, StellarAssetClient},
    vec, Address, Env, IntoVal, Vec,
};

use crate::{
    issue_18_test::{FailableToken, FailableTokenClient},
    Allocation, Beneficiary, FailedPayoutRequest, FailedPayoutRetryStatus, GuardianSpec,
    WillContract, WillContractClient, WillError, WillStatus,
};

const DAY: u64 = 86_400;

fn advance(env: &Env, days: u64) {
    env.ledger().with_mut(|l| l.timestamp += days * DAY);
}

fn setup_token(env: &Env, admin: &Address, owner: &Address, amount: i128) -> Address {
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    let token = sac.address();
    if amount > 0 {
        StellarAssetClient::new(env, &token).mint(owner, &amount);
    }
    token
}

#[test]
fn issue_440_min_bounty_met_releases_and_pays_keeper() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let beneficiary = Address::generate(&env);
    let keeper = Address::generate(&env);
    let token = setup_token(&env, &owner, &owner, 10_000);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 10_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &30,
        &7,
        &vec![&env],
        &0,
        &None,
        &100, // 1% keeper bounty = 100
    );

    advance(&env, 31);
    client.trigger_will(&will_id);
    advance(&env, 8);

    client.release_inheritance_min_bounty(&will_id, &Some(keeper.clone()), &token, &100);

    let token_client = TokenClient::new(&env, &token);
    assert_eq!(client.get_will_status(&will_id), WillStatus::Released);
    assert_eq!(token_client.balance(&keeper), 100);
    assert_eq!(token_client.balance(&beneficiary), 9_900);
    assert_eq!(token_client.balance(&contract_id), 0);
}

#[test]
fn issue_440_unmet_min_bounty_leaves_estate_triggered_and_funds_intact() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let beneficiary = Address::generate(&env);
    let keeper = Address::generate(&env);
    let token = setup_token(&env, &owner, &owner, 10_000);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 10_000_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &30,
        &7,
        &vec![&env],
        &0,
        &None,
        &100, // 1% = 100
    );

    // Owner reduces keeper bounty to 0.5% (50) before trigger.
    client.update_will_settings(
        &will_id,
        &owner,
        &None,
        &None,
        &None,
        &None,
        &None,
        &Some(50),
    );

    advance(&env, 31);
    client.trigger_will(&will_id);
    advance(&env, 8);

    // Keeper expected 100, but only 50 is available -> rejected.
    let res =
        client.try_release_inheritance_min_bounty(&will_id, &Some(keeper.clone()), &token, &100);
    assert_eq!(res, Err(Ok(WillError::MinBountyNotMet)));

    // Calling without a keeper (caller = None) or with owner as caller also fails the min bounty check.
    assert_eq!(
        client.try_release_inheritance_min_bounty(&will_id, &None, &token, &1),
        Err(Ok(WillError::MinBountyNotMet))
    );
    assert_eq!(
        client.try_release_inheritance_min_bounty(&will_id, &Some(owner.clone()), &token, &1,),
        Err(Ok(WillError::MinBountyNotMet))
    );
    // Non-positive minimum bound is rejected with ZeroAmount.
    assert_eq!(
        client.try_release_inheritance_min_bounty(&will_id, &Some(keeper.clone()), &token, &0,),
        Err(Ok(WillError::ZeroAmount))
    );

    // Estate remains Triggered and all funds remain intact in the contract.
    let token_client = TokenClient::new(&env, &token);
    assert_eq!(client.get_will_status(&will_id), WillStatus::Triggered);
    assert_eq!(token_client.balance(&contract_id), 10_000);
    assert_eq!(token_client.balance(&keeper), 0);
    assert_eq!(token_client.balance(&beneficiary), 0);
    assert!(client.get_triggered_wills(&None, &10).contains(will_id));
}

#[test]
fn issue_441_partial_payout_cumulative_rounding_and_rollback() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let b1 = Address::generate(&env);
    let b2 = Address::generate(&env);

    let token_id = env.register(FailableToken, ());
    let token_client = FailableTokenClient::new(&env, &token_id);
    // Odd amount 101 split 5000 / 5000 bps -> b1 gets 50, b2 (last percentage) gets 51.
    token_client.mint(&owner, &101);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_id.clone(), 101_i128)],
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
        &30,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    advance(&env, 31);
    client.trigger_will(&will_id);
    advance(&env, 8);

    token_client.set_fail_all(&true);
    client.release_inheritance(&will_id, &None);

    assert_eq!(
        client.get_failed_payout_amount(&will_id, &token_id, &b1),
        Some(50)
    );
    assert_eq!(
        client.get_failed_payout_amount(&will_id, &token_id, &b2),
        Some(51)
    );

    // Failed-transfer rollback: while token is paused, partial recovery fails and leaves debt intact.
    let paused_attempt = client.try_retry_failed_payout_partial(&will_id, &token_id, &b2, &25);
    assert!(paused_attempt.is_err());
    assert_eq!(
        client.get_failed_payout_amount(&will_id, &token_id, &b2),
        Some(51)
    );
    assert_eq!(token_client.balance(&b2), 0);

    // Unpause token and test invalid bounds.
    token_client.set_fail_all(&false);
    assert_eq!(
        client.try_retry_failed_payout_partial(&will_id, &token_id, &b2, &0),
        Err(Ok(WillError::ZeroAmount))
    );
    assert_eq!(
        client.try_retry_failed_payout_partial(&will_id, &token_id, &b2, &52),
        Err(Ok(WillError::InsufficientBalance))
    );

    // Cumulative recovery of b2's 51 in 3 installments: 20 + 20 + 11 = 51.
    assert_eq!(
        client.retry_failed_payout_partial(&will_id, &token_id, &b2, &20),
        31
    );
    assert_eq!(
        client.get_failed_payout_amount(&will_id, &token_id, &b2),
        Some(31)
    );
    assert_eq!(token_client.balance(&b2), 20);

    assert_eq!(
        client.retry_failed_payout_partial(&will_id, &token_id, &b2, &20),
        11
    );
    assert_eq!(
        client.get_failed_payout_amount(&will_id, &token_id, &b2),
        Some(11)
    );
    assert_eq!(token_client.balance(&b2), 40);

    assert_eq!(
        client.retry_failed_payout_partial(&will_id, &token_id, &b2, &11),
        0
    );
    assert_eq!(
        client.get_failed_payout_amount(&will_id, &token_id, &b2),
        None
    );
    assert_eq!(token_client.balance(&b2), 51);

    // Further recovery after settlement fails with NoFailedPayout.
    assert_eq!(
        client.try_retry_failed_payout_partial(&will_id, &token_id, &b2, &1),
        Err(Ok(WillError::NoFailedPayout))
    );
}

#[test]
fn issue_441_partial_payout_requires_recipient_auth() {
    let env = Env::default();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let recipient = Address::generate(&env);
    let token_id = env.register(FailableToken, ());
    let token_client = FailableTokenClient::new(&env, &token_id);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    env.mock_all_auths();
    token_client.mint(&owner, &100);
    let will_id = client.create_will(
        &owner,
        &vec![&env, (token_id.clone(), 100_i128)],
        &vec![
            &env,
            Beneficiary {
                address: recipient.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &30,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );
    advance(&env, 31);
    client.trigger_will(&will_id);
    advance(&env, 8);
    token_client.set_fail_all(&true);
    client.release_inheritance(&will_id, &None);
    token_client.set_fail_all(&false);

    // Clear mock_all_auths by providing explicit auth for recipient only.
    env.set_auths(&[]);
    assert!(client
        .try_retry_failed_payout_partial(&will_id, &token_id, &recipient, &40)
        .is_err());

    env.mock_auths(&[MockAuth {
        address: &recipient,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "retry_failed_payout_partial",
            args: (will_id, token_id.clone(), recipient.clone(), 40_i128).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert_eq!(
        client.retry_failed_payout_partial(&will_id, &token_id, &recipient, &40),
        60
    );
}

#[test]
fn issue_442_batch_retry_outcomes_ordered_and_attributable() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let beneficiary = Address::generate(&env);
    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    // Create two failable-token wills with failed payouts.
    let token_ok = env.register(FailableToken, ());
    let token_ok_client = FailableTokenClient::new(&env, &token_ok);
    token_ok_client.mint(&owner, &500);

    let token_fail = env.register(FailableToken, ());
    let token_fail_client = FailableTokenClient::new(&env, &token_fail);
    token_fail_client.mint(&owner, &300);

    let will_ok = client.create_will(
        &owner,
        &vec![&env, (token_ok.clone(), 500_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &30,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );
    let will_fail = client.create_will(
        &owner,
        &vec![&env, (token_fail.clone(), 300_i128)],
        &vec![
            &env,
            Beneficiary {
                address: beneficiary.clone(),
                allocation: Allocation::Percentage(10_000),
            },
        ],
        &30,
        &7,
        &vec![&env],
        &0,
        &None,
        &0,
    );

    advance(&env, 31);
    client.trigger_will(&will_ok);
    client.trigger_will(&will_fail);
    advance(&env, 8);

    token_ok_client.set_fail_all(&true);
    token_fail_client.set_fail_all(&true);
    client.release_inheritance(&will_ok, &None);
    client.release_inheritance(&will_fail, &None);

    // Unpause only token_ok; keep token_fail paused to trigger TransferFailed.
    token_ok_client.set_fail_all(&false);

    let req_ok = FailedPayoutRequest {
        will_id: will_ok,
        token: token_ok.clone(),
        recipient: beneficiary.clone(),
    };
    let req_missing = FailedPayoutRequest {
        will_id: 9999,
        token: token_ok.clone(),
        recipient: beneficiary.clone(),
    };
    let req_refused = FailedPayoutRequest {
        will_id: will_fail,
        token: token_fail.clone(),
        recipient: beneficiary.clone(),
    };

    // Order: [success, absent, refusal, repeated_success]
    let requests = vec![
        &env,
        req_ok.clone(),
        req_missing.clone(),
        req_refused.clone(),
        req_ok.clone(),
    ];

    let outcomes = client.batch_retry_payout_outcomes(&requests);
    assert_eq!(outcomes.len(), 4);

    let o0 = outcomes.get(0).unwrap();
    assert_eq!(o0.request, req_ok);
    assert_eq!(o0.status, FailedPayoutRetryStatus::Succeeded(500));

    let o1 = outcomes.get(1).unwrap();
    assert_eq!(o1.request, req_missing);
    assert_eq!(o1.status, FailedPayoutRetryStatus::NoFailedPayout);

    let o2 = outcomes.get(2).unwrap();
    assert_eq!(o2.request, req_refused);
    assert_eq!(o2.status, FailedPayoutRetryStatus::TransferFailed(300));

    let o3 = outcomes.get(3).unwrap();
    assert_eq!(o3.request, req_ok);
    assert_eq!(o3.status, FailedPayoutRetryStatus::NoFailedPayout);

    // Verify no double-payment and refused debt remains recorded.
    assert_eq!(token_ok_client.balance(&beneficiary), 500);
    assert_eq!(token_fail_client.balance(&beneficiary), 0);
    assert_eq!(
        client.get_failed_payout_amount(&will_ok, &token_ok, &beneficiary),
        None
    );
    assert_eq!(
        client.get_failed_payout_amount(&will_fail, &token_fail, &beneficiary),
        Some(300)
    );
}

#[test]
fn issue_443_guardian_discovery_lifecycle_and_pagination() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let owner = Address::generate(&env);
    let beneficiary = Address::generate(&env);
    let g1 = Address::generate(&env);
    let g2 = Address::generate(&env);
    let g3 = Address::generate(&env);
    let token = setup_token(&env, &owner, &owner, 100_000);

    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    let ben_vec = vec![
        &env,
        Beneficiary {
            address: beneficiary.clone(),
            allocation: Allocation::Percentage(10_000),
        },
    ];

    // 1. Creation: create 4 wills with g1, 1 with g2.
    let w1 = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 1_000_i128)],
        &ben_vec,
        &30,
        &7,
        &vec![&env, g1.clone()],
        &1,
        &None,
        &0,
    );
    let w2 = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 1_000_i128)],
        &ben_vec,
        &30,
        &7,
        &vec![&env, g1.clone(), g2.clone()],
        &1,
        &None,
        &0,
    );
    let w3 = client.clone_will(&w1, &owner, &vec![&env, (token.clone(), 1_000_i128)]);
    let w4 = client.create_will(
        &owner,
        &vec![&env, (token.clone(), 1_000_i128)],
        &ben_vec,
        &30,
        &7,
        &vec![&env, g1.clone()],
        &1,
        &None,
        &0,
    );

    // Bounded pagination for g1: [w1, w2, w3, w4] in pages of 2.
    let page1 = client.get_wills_by_guardian(&g1, &None, &2);
    assert_eq!(page1.len(), 2);
    assert_eq!(page1.get(0).unwrap().id, w1);
    assert_eq!(page1.get(1).unwrap().id, w2);

    let page2 = client.get_wills_by_guardian(&g1, &Some(w2), &2);
    assert_eq!(page2.len(), 2);
    assert_eq!(page2.get(0).unwrap().id, w3);
    assert_eq!(page2.get(1).unwrap().id, w4);

    let page3 = client.get_wills_by_guardian(&g1, &Some(w4), &2);
    assert_eq!(page3.len(), 0);

    // 2. Replacement: replace g1 with g3 on w2 via update_guardians_weighted.
    client.update_guardians_weighted(
        &w2,
        &owner,
        &vec![
            &env,
            GuardianSpec {
                address: g2.clone(),
                weight: 1,
            },
            GuardianSpec {
                address: g3.clone(),
                weight: 1,
            },
        ],
        &1,
    );

    let g1_after_replace = client.get_wills_by_guardian(&g1, &None, &10);
    assert_eq!(g1_after_replace.len(), 3);
    assert!(!g1_after_replace.iter().any(|w| w.id == w2));

    let g3_after_replace = client.get_wills_by_guardian(&g3, &None, &10);
    assert_eq!(g3_after_replace.len(), 1);
    assert_eq!(g3_after_replace.get(0).unwrap().id, w2);

    // 3. Closure: cancel w1, release+close w3, merge w4 into w2.
    client.cancel_will(&w1, &owner);
    assert!(!client
        .get_wills_by_guardian(&g1, &None, &10)
        .iter()
        .any(|w| w.id == w1));

    advance(&env, 31);
    client.trigger_will(&w3);
    advance(&env, 8);
    client.release_inheritance(&w3, &None);
    client.close_will(&w3, &owner);
    assert!(!client
        .get_wills_by_guardian(&g1, &None, &10)
        .iter()
        .any(|w| w.id == w3));

    // Merge w4 (has g1) into w2 (has g2, g3) -> w4 is cancelled, g1 is now on w2.
    client.merge_wills(&owner, &w2, &w4);
    let g1_final = client.get_wills_by_guardian(&g1, &None, &10);
    assert_eq!(g1_final.len(), 1);
    assert_eq!(g1_final.get(0).unwrap().id, w2);
}
