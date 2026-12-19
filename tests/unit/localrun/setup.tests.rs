use super::*;

pub(super) fn setup(workload: WorkloadRef) -> LocalSetup {
    LocalSetup {
        workload,
        project: String::new(),
        main_class: String::new(),
        module: String::new(),
        intercept: false,
        ports: BTreeMap::new(),
    }
}

#[test]
fn ids_are_short_and_unique() {
    let orders_api = |context: &str| WorkloadRef::new(context, "orders", "deployment/orders-api").unwrap();
    let mut setups = BTreeMap::new();
    assert_eq!(new_id(&setups, &orders_api("dev")), "orders-api");
    setups.insert("orders-api".to_string(), setup(orders_api("dev")));
    assert_eq!(new_id(&setups, &orders_api("dev")), "orders-api", "the same workload keeps its id");
    assert_eq!(new_id(&setups, &orders_api("test")), "orders-api-orders");
    setups.insert("orders-api-orders".to_string(), setup(orders_api("test")));
    assert_eq!(new_id(&setups, &orders_api("prod")), "orders-api-2");
    assert!(valid_id("orders-api-2") && !valid_id("../x") && !valid_id(""));
}

/// Found by the property test. A long name with the namespace gave an id that `valid_id` refused.
#[test]
fn ids_of_long_names_are_cut_to_fit() {
    let name = format!("a{}", "b".repeat(200));
    let w = WorkloadRef::new("dev", "orders", &format!("deployment/{name}")).unwrap();
    let first = new_id(&BTreeMap::new(), &w);
    assert_eq!(first, name[..120]);
    let setups = BTreeMap::from([(first.clone(), setup(WorkloadRef::new("test", "orders", &format!("deployment/{name}")).unwrap()))]);
    let second = new_id(&setups, &w);
    assert_eq!(second, format!("{}-orders", &name[..113]));
    assert!(valid_id(&second));
}
