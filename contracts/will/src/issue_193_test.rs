#![cfg(test)]

use soroban_sdk::{testutils::Address as _, token, Address, Env};

use crate::{WillContract, WillContractClient};

fn setup(env: &Env) -> (WillContractClient<'_>, Address, Address, Address) {
    let contract_id = env.register_contract(None, WillContract);
    let client = WillContractClient::new(env, &contract_id);

    let owner = Address::generate(env);
    let beneficiary = Address::generate(env);
    let token_admin = Address::generate(env);
    let token_id = env.register_stellar_asset_contract(token_admin.clone());
    let token_client = token::StellarAssetClient::new(env, &token_id);
    token_client.mint(&owner, &1_000_000);

    (client, owner, beneficiary, token_id)
}

#[test]
fn test_conditional_top_up_rejects_stale_configuration() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, owner, beneficiary, token_id) = setup(&env);

    client.initialize(&owner, &token_id);
    client.allocate(&owner, &beneficiary, &500_000);

    // Capture the configuration commitment at the time the funding
    // operation was signed.
    let expected_config = client.get_estate_config_hash();

    // The allocation is edited after signing, making the signed funding
    // operation stale.
    client.allocate(&owner, &beneficiary, &750_000);

    let token_client = token::Client::new(&env, &token_id);
    let balance_before = token_client.balance(&owner);

    // The conditional top-up must fail because the expected configuration
    // no longer matches the current estate configuration.
    let result = client.try_top_up_with_config(&owner, &100_000, &expected_config);
    assert!(result.is_err());

    // No transfer may have occurred.
    assert_eq!(token_client.balance(&owner), balance_before);
}

#[test]
fn test_conditional_top_up_succeeds_with_current_configuration() {
    let env = Env::default();
    env.mock_all_auths();

    let (client, owner, beneficiary, token_id) = setup(&env);

    client.initialize(&owner, &token_id);
    client.allocate(&owner, &beneficiary, &500_000);

    let expected_config = client.get_estate_config_hash();

    let token_client = token::Client::new(&env, &token_id);
    let balance_before = token_client.balance(&owner);

    client.top_up_with_config(&owner, &100_000, &expected_config);

    assert_eq!(token_client.balance(&owner), balance_before - 100_000);
}
