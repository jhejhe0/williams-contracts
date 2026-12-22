use soroban_sdk::{testutils::Address as _, Address, Env, Vec};

use crate::{BatchCheckInOutcome, WillContract, WillContractClient};

fn setup(env: &Env) -> (WillContractClient<'_>, Address, Address) {
    let contract_id = env.register_contract(None, WillContract);
    let client = WillContractClient::new(env, &contract_id);
    let owner = Address::generate(env);
    let beneficiary = Address::generate(env);
    client.initialize(&owner);
    (client, owner, beneficiary)
}

#[test]
fn batch_check_in_reports_per_id_outcomes() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, owner, beneficiary) = setup(&env);

    let eligible = client.create_will(&owner, &beneficiary, &1_000, &100);
    let ineligible = client.create_will(&owner, &beneficiary, &1_000, &100);
    let unchanged = client.create_will(&owner, &beneficiary, &1_000, &100);

    // Advance the eligible will so it can be checked in.
    client.check_in(&eligible);
    // Mark the ineligible will as released so it can no longer be checked in.
    client.release(&ineligible);

    let ids = Vec::from_array(&env, [eligible, ineligible, unchanged]);
    let outcomes = client.batch_check_in(&ids);

    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes.get(0).unwrap(), BatchCheckInOutcome::CheckedIn);
    assert_eq!(outcomes.get(1).unwrap(), BatchCheckInOutcome::Ineligible);
    assert_eq!(outcomes.get(2).unwrap(), BatchCheckInOutcome::Unchanged);

    // Reconcile each reported outcome with the resulting contract state.
    assert!(client.get_will(&eligible).unwrap().checked_in);
    assert!(client.get_will(&ineligible).unwrap().released);
    assert!(!client.get_will(&unchanged).unwrap().checked_in);
}

/// Issue #434: the public limits record must be callable and must match the
/// validation constants compiled into the contract.
#[test]
fn contract_limits_match_validation_constants() {
    let env = Env::default();
    let contract_id = env.register(WillContract, ());
    let client = WillContractClient::new(&env, &contract_id);

    let limits = client.get_contract_limits();

    assert_eq!(limits.version, 1);
    assert_eq!(limits.max_beneficiaries, MAX_BENEFICIARIES);
    assert_eq!(limits.min_confirmation_delay, MIN_CONFIRMATION_DELAY);
}

#[test]
fn batch_check_in_preserves_order_and_handles_empty() {
    let env = Env::default();
    env.mock_all_auths();
    let (client, owner, beneficiary) = setup(&env);

    let empty = Vec::<u64>::new(&env);
    assert_eq!(client.batch_check_in(&empty).len(), 0);

    let first = client.create_will(&owner, &beneficiary, &1_000, &100);
    let second = client.create_will(&owner, &beneficiary, &1_000, &100);
    client.check_in(&first);

    let ids = Vec::from_array(&env, [first, second]);
    let outcomes = client.batch_check_in(&ids);

    assert_eq!(outcomes.get(0).unwrap(), BatchCheckInOutcome::Unchanged);
    assert_eq!(outcomes.get(1).unwrap(), BatchCheckInOutcome::CheckedIn);
    assert!(client.get_will(&second).unwrap().checked_in);
}
