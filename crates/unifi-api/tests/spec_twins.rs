//! The `Spec…` twins: a list that can be filled by references is written even when empty, so
//! the API type it converts into, which still requires the list, deserializes.

use serde_json::{from_value, json, to_value};
use unifi_api::types::{
    CreateOrUpdateFirewallZone, OrderedFirewallPolicyIDs, ResourceReference,
    SpecCreateOrUpdateFirewallZone, SpecOrderedFirewallPolicyIDs,
};

fn without(mut value: serde_json::Value, key: &str) -> serde_json::Value {
    value.as_object_mut().unwrap().remove(key);
    value
}

#[test]
fn emptied_ordering_lists_are_written() {
    let spec = SpecOrderedFirewallPolicyIDs {
        before_system_defined_refs: vec![ResourceReference {
            name: "allow-dns".into(),
        }],
        ..Default::default()
    };
    let value = to_value(&spec).unwrap();
    assert_eq!(value["afterSystemDefined"], json!([]), "{value}");
    assert_eq!(value["beforeSystemDefined"], json!([]), "{value}");
    assert!(value.get("afterSystemDefinedRefs").is_none(), "{value}");

    let body: OrderedFirewallPolicyIDs =
        from_value(without(value, "beforeSystemDefinedRefs")).unwrap();
    assert!(body.after_system_defined.is_empty());
}

#[test]
fn zone_without_networks_forms_an_api_object() {
    let spec = SpecCreateOrUpdateFirewallZone {
        name: "Quarantine".into(),
        network_ids: Vec::new(),
        network_refs: Vec::new(),
    };
    let value = to_value(&spec).unwrap();
    assert_eq!(value["networkIds"], json!([]), "{value}");
    let body: CreateOrUpdateFirewallZone = from_value(value).unwrap();
    assert!(body.network_ids.is_empty());
}
