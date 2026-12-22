#![cfg(test)]

use crate::*;
use soroban_sdk::{testutils::Address as _, token, Address, Env, Vec};

fn setup(env: &Env) -> (WillContractClient<'static>, Address, Address, Address, Address) {
    env.mock_all_auths();
    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(env, &contract_id);

    let owner = Address::generate(env);
    let recipient = Address::generate(env);
    let token_admin = Address::generate(env);
    let token_id = env.register_stellar_asset_contract_v2(token_admin.clone()).address();
    let token_client = token::StellarAssetClient::new(env, &token_id);
    token_client.mint(&owner, &1_000_000);

    (client, owner, recipient, token_id, token_admin)
}

#[test]
fn test_payout_receipt_lookup_after_retry_resolves() {
    let env = Env::default();
    let (client, owner, recipient, token_id, _token_admin) = setup(&env);

    let mut recipients = Vec::new(&env);
    recipients.push_back(recipient.clone());

    let will_id = client.create_will(&owner, &token_id, &100_000, &recipients, &10);

    // Simulate a failed payout attempt that leaves debt outstanding.
    client.record_failed_payout(&will_id, &recipient, &token_id, &50_000);
    assert_eq!(client.get_failed_payout_amount(&will_id, &recipient), 50_000);

    // Retry resolves the debt.
    client.retry_failed_payout(&will_id, &recipient);
    assert_eq!(client.get_failed_payout_amount(&will_id, &recipient), 0);

    // Receipt lookup must remain stable across repeated queries after resolution.
    let receipt_first = client.get_payout_receipt(&will_id, &recipient);
    let receipt_second = client.get_payout_receipt(&will_id, &recipient);

    assert_eq!(receipt_first, receipt_second);
    assert_eq!(receipt_first.token, token_id);
    assert_eq!(receipt_first.amount, 50_000);
    assert_eq!(receipt_first.destination, recipient);
}

#[test]
fn test_payout_receipt_absent_for_unknown_recipient() {
    let env = Env::default();
    let (client, owner, recipient, token_id, _token_admin) = setup(&env);

    let mut recipients = Vec::new(&env);
    recipients.push_back(recipient.clone());

    let will_id = client.create_will(&owner, &token_id, &100_000, &recipients, &10);

    // No retry has occurred, so no receipt should exist.
    assert!(client.try_get_payout_receipt(&will_id, &recipient).is_err());
}
