#![cfg(test)]

use soroban_sdk::{testutils::Address as _, token, Address, Env, Vec};

use crate::{WillContract, WillContractClient};

fn setup(env: &Env) -> (WillContractClient<'_>, Address, Address, Address) {
    let contract_id = env.register_contract(None, WillContract);
    let client = WillContractClient::new(env, &contract_id);
    let owner = Address::generate(env);
    let token_a = env.register_stellar_asset_contract(owner.clone());
    let token_b = env.register_stellar_asset_contract(owner.clone());
    (client, owner, token_a, token_b)
}

#[test]
fn split_rejects_secondary_below_configured_minimum() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, owner, token_a, token_b) = setup(&env);
    let child = Address::generate(&env);

    let token_a_client = token::StellarAssetClient::new(&env, &token_a);
    let token_b_client = token::StellarAssetClient::new(&env, &token_b);
    token_a_client.mint(&owner, &1_000);
    token_b_client.mint(&owner, &1_000);

    client.init(&owner);
    client.add_token(&owner, &token_a);
    client.add_token(&owner, &token_b);

    // Owner opts into a minimum child balance for the secondary token.
    client.set_min_child_balance(&owner, &token_b, &500);

    let before_children = client.get_children(&owner);
    let before_index = client.get_index(&owner);

    // Split would leave the child with 100 of token_b, below the 500 minimum.
    let result = client.try_split(&owner, &child, &100);
    assert!(result.is_err());

    // Atomic failure: no child ID, transfer, or index mutation committed.
    assert_eq!(client.get_children(&owner), before_children);
    assert_eq!(client.get_index(&owner), before_index);
    assert_eq!(token_b_client.balance(&child), 0);
    assert_eq!(token_b_client.balance(&owner), 1_000);
}

#[test]
fn split_succeeds_when_secondary_meets_minimum() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, owner, token_a, token_b) = setup(&env);
    let child = Address::generate(&env);

    let token_a_client = token::StellarAssetClient::new(&env, &token_a);
    let token_b_client = token::StellarAssetClient::new(&env, &token_b);
    token_a_client.mint(&owner, &1_000);
    token_b_client.mint(&owner, &1_000);

    client.init(&owner);
    client.add_token(&owner, &token_a);
    client.add_token(&owner, &token_b);
    client.set_min_child_balance(&owner, &token_b, &500);

    client.split(&owner, &child, &500);

    assert_eq!(token_b_client.balance(&child), 500);
    assert_eq!(token_b_client.balance(&owner), 500);
}

#[test]
fn split_unchanged_when_no_minimum_configured() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, owner, token_a, token_b) = setup(&env);
    let child = Address::generate(&env);

    let token_a_client = token::StellarAssetClient::new(&env, &token_a);
    let token_b_client = token::StellarAssetClient::new(&env, &token_b);
    token_a_client.mint(&owner, &1_000);
    token_b_client.mint(&owner, &1_000);

    client.init(&owner);
    client.add_token(&owner, &token_a);
    client.add_token(&owner, &token_b);

    // No minimum configured: small secondary balance is allowed.
    client.split(&owner, &child, &1);

    assert_eq!(token_b_client.balance(&child), 1);
    assert_eq!(token_b_client.balance(&owner), 999);
}
