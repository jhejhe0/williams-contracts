use soroban_sdk::{testutils::Address as _, Address, Env, Vec};

use crate::{WillContract, WillContractClient};

fn setup() -> (Env, WillContractClient<'static>, Address, Address) {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register_contract(None, WillContract);
    let client = WillContractClient::new(&env, &contract_id);
    let owner = Address::generate(&env);
    let delegate = Address::generate(&env);
    (env, client, owner, delegate)
}

#[test]
fn test_duplicate_delegate_assignment_emits_once() {
    let (env, client, owner, delegate) = setup();

    client.set_delegate(&owner, &Some(delegate.clone()));
    client.set_delegate(&owner, &Some(delegate.clone()));

    let events = env.events().all();
    let delegate_set_count = events
        .iter()
        .filter(|e| e.1.first().map(|t| t == &soroban_sdk::symbol_short!("delegate_set")).unwrap_or(false))
        .count();
    assert_eq!(delegate_set_count, 1);
}

#[test]
fn test_duplicate_delegate_clear_emits_once() {
    let (env, client, owner, delegate) = setup();

    client.set_delegate(&owner, &Some(delegate.clone()));
    client.set_delegate(&owner, &None);
    client.set_delegate(&owner, &None);

    let events = env.events().all();
    let delegate_cleared_count = events
        .iter()
        .filter(|e| e.1.first().map(|t| t == &soroban_sdk::symbol_short!("delegate_cleared")).unwrap_or(false))
        .count();
    assert_eq!(delegate_cleared_count, 1);
}
