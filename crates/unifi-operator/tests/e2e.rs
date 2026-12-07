//! End to end against a real API server and a mocked console.
//!
//! Needs a cluster: set `UNIFI_OPERATOR_E2E_KUBECONFIG` to a kubeconfig (a throwaway k3s in
//! Docker works). Without it the test passes trivially so `cargo test` stays green offline.
//!
//! Flow: install the CRDs, create a ProviderConfig + Secret pointing at wiremock, create a
//! FirewallZone with `managementPolicies: [Observe]` and no external name, reconcile, and
//! check that it adopted the console's zone by name and reported drift without writing. Then
//! allow `Update`, reconcile again, and check the PUT happened and drift cleared.

use std::{sync::Arc, time::Duration};

use k8s_openapi::{
    api::core::v1::{Namespace, Secret},
    apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition,
};
use kube::{
    Api, Client, ResourceExt,
    api::{DeleteParams, Patch, PatchParams, PostParams},
    config::{KubeConfigOptions, Kubeconfig},
};
use serde_json::json;
use unifi_operator::{
    annotations,
    crd::{ConditionType, ManagementPolicy, Reason},
    kinds::{self, FirewallZone, Network},
    reconcile::{Context, reconcile},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param},
};

const SITE: &str = "7a1f8a2e-5a5f-4a53-9e1a-0c5d2a1b3c4d";
const ZONE: &str = "11111111-2222-3333-4444-555555555555";
const NET_A: &str = "aaaaaaaa-0000-0000-0000-000000000001";
const NET_B: &str = "aaaaaaaa-0000-0000-0000-000000000002";
const NEW_ZONE: &str = "99999999-2222-3333-4444-555555555555";

async fn cluster() -> Option<Client> {
    let path = std::env::var("UNIFI_OPERATOR_E2E_KUBECONFIG").ok()?;
    let kubeconfig = Kubeconfig::read_from(path).expect("read kubeconfig");
    let config = kube::Config::from_custom_kubeconfig(kubeconfig, &KubeConfigOptions::default())
        .await
        .expect("kube config");
    Some(Client::try_from(config).expect("kube client"))
}

fn zone_json(network_ids: &[&str]) -> serde_json::Value {
    json!({
        "id": ZONE,
        "name": "IoT",
        "networkIds": network_ids,
        "metadata": { "origin": "USER_DEFINED" }
    })
}

fn page(data: Vec<serde_json::Value>) -> serde_json::Value {
    json!({ "offset": 0, "limit": 200, "count": data.len(), "totalCount": data.len(), "data": data })
}

async fn console() -> MockServer {
    let server = MockServer::start().await;
    let p = |s: &str| format!("/proxy/network/integration/v1{s}");
    Mock::given(method("GET"))
        .and(path(p("/info")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"applicationVersion": "10.1.0"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(p("/sites")))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(vec![
            json!({"id": SITE, "internalReference": "default", "name": "Home"}),
        ])))
        .mount(&server)
        .await;
    // Console state: the zone exists with one network; desired state has two.
    Mock::given(method("GET"))
        .and(path(p(&format!("/sites/{SITE}/firewall/zones"))))
        .and(query_param("offset", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(vec![zone_json(&[NET_A])])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(p(&format!("/sites/{SITE}/firewall/zones/{ZONE}"))))
        .and(header("x-api-key", "e2e-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(zone_json(&[NET_A])))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(p(&format!("/sites/{SITE}/firewall/zones/{ZONE}"))))
        .respond_with(ResponseTemplate::new(200).set_body_json(zone_json(&[NET_A, NET_B])))
        .expect(1)
        .named("update zone")
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn observe_then_update_a_firewall_zone() {
    let Some(kube) = cluster().await else {
        eprintln!("skipping: UNIFI_OPERATOR_E2E_KUBECONFIG not set");
        return;
    };
    let console = console().await;
    let ssa = PatchParams::apply("e2e").force();

    let crds: Api<CustomResourceDefinition> = Api::all(kube.clone());
    for crd in kinds::crds() {
        crds.patch(&crd.name_any(), &ssa, &Patch::Apply(&crd))
            .await
            .expect("install crd");
    }
    // Established CRDs take a moment to serve.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let ns = format!("e2e-{}", &uuid::Uuid::new_v4().to_string()[..8]);
    let namespaces: Api<Namespace> = Api::all(kube.clone());
    namespaces
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({"metadata": {"name": ns}})).unwrap(),
        )
        .await
        .expect("namespace");

    let secrets: Api<Secret> = Api::namespaced(kube.clone(), &ns);
    secrets
        .create(
            &PostParams::default(),
            &serde_json::from_value(
                json!({"metadata": {"name": "console"}, "stringData": {"api-key": "e2e-key"}}),
            )
            .unwrap(),
        )
        .await
        .expect("secret");

    let providers: Api<unifi_operator::crd::ProviderConfig> = Api::namespaced(kube.clone(), &ns);
    providers
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "apiVersion": "unifi.vcc.sh/v1alpha1", "kind": "ProviderConfig",
                "metadata": {"name": "default"},
                "spec": {"console": console.uri(), "apiKeySecretRef": {"name": "console"}}
            }))
            .unwrap(),
        )
        .await
        .expect("provider config");

    let zones: Api<FirewallZone> = Api::namespaced(kube.clone(), &ns);
    zones
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "apiVersion": "network.unifi.vcc.sh/v1alpha1", "kind": "FirewallZone",
                "metadata": {"name": "iot"},
                "spec": {
                    "managementPolicies": ["Observe"],
                    "forProvider": {"name": "IoT", "networkIds": [NET_A, NET_B]}
                }
            }))
            .unwrap(),
        )
        .await
        .expect("create FirewallZone (schema accepted)");

    let ctx = Arc::new(Context::new(kube.clone(), Duration::from_secs(300)));
    let run = |ctx: Arc<Context>, passes: usize| {
        let zones = zones.clone();
        async move {
            for _ in 0..passes {
                let obj = zones.get("iot").await.unwrap();
                reconcile::<FirewallZone>(Arc::new(obj), ctx.clone())
                    .await
                    .expect("reconcile");
            }
            zones.get("iot").await.unwrap()
        }
    };

    // First pass adds the finalizer, second reconciles.
    let observed = run(ctx.clone(), 2).await;
    let status = observed.status.clone().expect("status written");
    let cond = |t: ConditionType| {
        status
            .conditions
            .iter()
            .find(|c| c.type_ == t)
            .cloned()
            .unwrap_or_else(|| panic!("no {t:?} condition"))
    };
    assert_eq!(
        status.external_name.as_deref(),
        Some(ZONE),
        "adopted by name"
    );
    assert!(
        cond(ConditionType::Synced).is_true(),
        "{:?}",
        cond(ConditionType::Synced)
    );
    assert!(cond(ConditionType::Ready).is_true());
    let up_to_date = cond(ConditionType::UpToDate);
    assert!(!up_to_date.is_true());
    assert_eq!(up_to_date.reason, Reason::UpdateNotAllowed);
    assert!(
        up_to_date.message.contains("networkIds"),
        "{}",
        up_to_date.message
    );
    assert_eq!(status.at_provider.unwrap().0["name"], "IoT");
    assert!(
        observed
            .finalizers()
            .iter()
            .any(|f| f == unifi_operator::FINALIZER)
    );

    // Allow updates: the operator PUTs the desired zone and drift clears.
    zones
        .patch(
            "iot",
            &PatchParams::default(),
            &Patch::Merge(json!({"spec": {"managementPolicies": [ManagementPolicy::Observe, ManagementPolicy::Update]}})),
        )
        .await
        .unwrap();
    // One pass: the mock console keeps answering the old state, so a second pass would PUT again.
    let updated = run(ctx.clone(), 1).await;
    let status = updated.status.clone().unwrap();
    let up_to_date = status
        .conditions
        .iter()
        .find(|c| c.type_ == ConditionType::UpToDate)
        .unwrap();
    assert!(up_to_date.is_true(), "{up_to_date:?}");
    console.verify().await;

    // A zone naming a Network that does not exist yet waits for it: Ready=False with
    // ReferenceNotReady, not a reconcile error. Once the Network carries an external name the
    // zone moves on (here to Unavailable, since the mock console has no zone by that name).
    zones
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "apiVersion": "network.unifi.vcc.sh/v1alpha1", "kind": "FirewallZone",
                "metadata": {"name": "waiting"},
                "spec": {
                    "managementPolicies": ["Observe"],
                    "forProvider": {"name": "Waiting", "networkRefs": [{"name": "lan"}]}
                }
            }))
            .unwrap(),
        )
        .await
        .expect("create waiting FirewallZone");
    let condition = |zone: &FirewallZone, type_: ConditionType| {
        zone.status
            .as_ref()
            .and_then(|s| s.conditions.iter().find(|c| c.type_ == type_).cloned())
            .unwrap_or_else(|| panic!("{type_:?} condition on {}", zone.name_any()))
    };
    // Finalizer pass, then the reconcile that waits.
    for _ in 0..2 {
        let obj = zones.get("waiting").await.unwrap();
        reconcile::<FirewallZone>(Arc::new(obj), ctx.clone())
            .await
            .expect("waiting is not an error");
    }
    let ready = condition(&zones.get("waiting").await.unwrap(), ConditionType::Ready);
    assert_eq!(ready.reason, Reason::ReferenceNotReady, "{ready:?}");
    assert!(ready.message.contains("Network \"lan\""), "{ready:?}");

    let networks: Api<Network> = Api::namespaced(kube.clone(), &ns);
    networks
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "apiVersion": "network.unifi.vcc.sh/v1alpha1", "kind": "Network",
                "metadata": {"name": "lan", "annotations": {"unifi.vcc.sh/external-name": NET_A}},
                "spec": {"managementPolicies": ["Observe"], "forProvider": {
                    "name": "LAN", "enabled": true, "management": "GATEWAY", "vlanId": 10
                }}
            }))
            .unwrap(),
        )
        .await
        .expect("create Network with external name");
    let obj = zones.get("waiting").await.unwrap();
    reconcile::<FirewallZone>(Arc::new(obj), ctx.clone())
        .await
        .expect("reference resolved");
    let ready = condition(&zones.get("waiting").await.unwrap(), ConditionType::Ready);
    assert_eq!(ready.reason, Reason::Unavailable, "{ready:?}");
    zones
        .delete("waiting", &DeleteParams::default())
        .await
        .unwrap();
    let obj = zones.get("waiting").await.unwrap();
    reconcile::<FirewallZone>(Arc::new(obj), ctx.clone())
        .await
        .expect("cleanup waiting");

    // Create: the console rejects the first POST, which is recorded and retried; the second
    // succeeds and records the id. Then a pending stamp newer than the success, with the external
    // name gone, is a create whose outcome was lost: the zone stops with CreateIncomplete and no
    // further POST is made.
    let p = |s: &str| format!("/proxy/network/integration/v1{s}");
    let zones_path = p(&format!("/sites/{SITE}/firewall/zones"));
    Mock::given(method("POST"))
        .and(path(zones_path.clone()))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"statusCode": 500})))
        .up_to_n_times(1)
        .named("create rejected once")
        .mount(&console)
        .await;
    let mut guests = zone_json(&[]);
    guests["id"] = json!(NEW_ZONE);
    guests["name"] = json!("Guests");
    Mock::given(method("POST"))
        .and(path(zones_path))
        .respond_with(ResponseTemplate::new(201).set_body_json(guests))
        .expect(1)
        .named("create zone")
        .mount(&console)
        .await;
    zones
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "apiVersion": "network.unifi.vcc.sh/v1alpha1", "kind": "FirewallZone",
                "metadata": {"name": "guests"},
                "spec": {
                    "managementPolicies": ["Observe", "Create"],
                    "forProvider": {"name": "Guests", "networkIds": []}
                }
            }))
            .unwrap(),
        )
        .await
        .expect("create guests FirewallZone");
    let pass = |expect_ok: bool| {
        let zones = zones.clone();
        let ctx = ctx.clone();
        async move {
            let obj = zones.get("guests").await.unwrap();
            let result = reconcile::<FirewallZone>(Arc::new(obj), ctx).await;
            assert_eq!(result.is_ok(), expect_ok, "{result:?}");
            zones.get("guests").await.unwrap()
        }
    };
    pass(true).await; // finalizer
    let rejected = pass(false).await;
    let stamp = |zone: &FirewallZone, key: &str| zone.annotations().get(key).cloned();
    assert!(stamp(&rejected, annotations::EXTERNAL_CREATE_PENDING).is_some());
    assert!(stamp(&rejected, annotations::EXTERNAL_CREATE_FAILED).is_some());
    assert!(stamp(&rejected, annotations::EXTERNAL_NAME).is_none());
    let created = pass(true).await;
    assert_eq!(
        stamp(&created, annotations::EXTERNAL_NAME).as_deref(),
        Some(NEW_ZONE)
    );
    assert!(
        stamp(&created, annotations::EXTERNAL_CREATE_SUCCEEDED)
            > stamp(&created, annotations::EXTERNAL_CREATE_PENDING)
    );
    assert!(condition(&created, ConditionType::Ready).is_true());
    zones
        .patch(
            "guests",
            &PatchParams::default(),
            &Patch::Merge(json!({"metadata": {"annotations": {
                annotations::EXTERNAL_NAME: null,
                annotations::EXTERNAL_CREATE_PENDING: chrono::Utc::now().to_rfc3339(),
            }}})),
        )
        .await
        .unwrap();
    let stuck = pass(true).await;
    let ready = condition(&stuck, ConditionType::Ready);
    assert_eq!(ready.reason, Reason::CreateIncomplete, "{ready:?}");
    assert!(ready.message.contains("external-name"), "{ready:?}");
    zones
        .delete("guests", &DeleteParams::default())
        .await
        .unwrap();
    let obj = zones.get("guests").await.unwrap();
    reconcile::<FirewallZone>(Arc::new(obj), ctx.clone())
        .await
        .expect("cleanup guests");

    // Deleting with the default Orphan policy removes the finalizer without a console DELETE.
    zones.delete("iot", &DeleteParams::default()).await.unwrap();
    let obj = zones.get("iot").await.unwrap();
    reconcile::<FirewallZone>(Arc::new(obj), ctx.clone())
        .await
        .expect("cleanup");
    assert!(
        zones.get_opt("iot").await.unwrap().is_none(),
        "finalizer released"
    );
    namespaces.delete(&ns, &DeleteParams::default()).await.ok();
}
