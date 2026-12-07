//! The client against a fake console: authentication header, pagination, retries, metrics
//! labels, empty and undecodable bodies.

use std::time::Duration;

use prometheus_client::{encoding::text::encode, registry::Registry};
use reqwest_metered::{Families, Metrics};
use serde_json::json;
use unifi_api::{ApiKey, Client, ConsoleAddress, Error, MAX_PAGE_SIZE, RetryConfig, op, types};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param},
};

const SITE: &str = "7a1f8a2e-5a5f-4a53-9e1a-0c5d2a1b3c4d";

async fn client(server: &MockServer) -> Client {
    client_with(server, None, None).await
}

async fn client_with(
    server: &MockServer,
    retry: Option<RetryConfig>,
    metrics: Option<Metrics>,
) -> Client {
    let mut builder = Client::builder(
        ConsoleAddress::parse(&server.uri()).unwrap(),
        ApiKey::try_new("test-key").unwrap(),
    );
    if let Some(retry) = retry {
        builder = builder.retry(retry);
    }
    if let Some(metrics) = metrics {
        builder = builder.metrics(metrics);
    }
    builder.build().unwrap()
}

/// Retries that finish in milliseconds.
fn fast_retry() -> RetryConfig {
    RetryConfig {
        max_retries: 2,
        min_backoff: Duration::from_millis(1),
        max_backoff: Duration::from_millis(5),
    }
}

fn exposition(metrics: &Metrics) -> String {
    let mut registry = Registry::default();
    metrics.families().register(&mut registry);
    let mut out = String::new();
    encode(&mut out, &registry).unwrap();
    out
}

fn error_body(status: u16, name: &str) -> serde_json::Value {
    json!({
        "statusCode": status,
        "statusName": name,
        "message": "boom",
        "requestPath": "/v1/x",
        "timestamp": "2026-01-01T00:00:00Z"
    })
}

fn zones_path() -> String {
    format!("/proxy/network/integration/v1/sites/{SITE}/firewall/zones")
}

fn new_zone() -> types::CreateOrUpdateFirewallZone {
    types::CreateOrUpdateFirewallZone {
        name: "z".to_string(),
        network_ids: vec![],
    }
}

fn page(offset: i64, total: i64, data: Vec<serde_json::Value>) -> serde_json::Value {
    json!({ "offset": offset, "limit": MAX_PAGE_SIZE, "count": data.len(), "totalCount": total, "data": data })
}

#[tokio::test]
async fn sends_api_key_and_reads_info() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/proxy/network/integration/v1/info"))
        .and(header("x-api-key", "test-key"))
        .and(header("accept", "application/json"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"applicationVersion": "10.1.0"})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let info = client(&server).await.info().await.unwrap();
    assert_eq!(info.application_version, "10.1.0");
}

struct NoQuery;

impl wiremock::Match for NoQuery {
    fn matches(&self, request: &wiremock::Request) -> bool {
        request.url.query().is_none()
    }
}

#[tokio::test]
async fn an_all_none_page_query_sends_no_query_string() {
    let server = MockServer::start().await;
    let zone = json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "name": "zone-1",
        "networkIds": [],
        "metadata": { "origin": "USER_DEFINED" }
    });
    Mock::given(method("GET"))
        .and(path(zones_path()))
        .and(NoQuery)
        .respond_with(ResponseTemplate::new(200).set_body_json(page(0, 1, vec![zone])))
        .expect(1)
        .mount(&server)
        .await;

    let result = client(&server)
        .await
        .execute(op::GetFirewallZones {
            site_id: SITE.parse().unwrap(),
            query: Default::default(),
        })
        .await;
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn pagination_walks_every_page() {
    let server = MockServer::start().await;
    let zone = |n: u32| {
        json!({
            "id": format!("00000000-0000-0000-0000-{n:012}"),
            "name": format!("zone-{n}"),
            "networkIds": [],
            "metadata": { "origin": "USER_DEFINED" }
        })
    };
    let zones_path = format!("/proxy/network/integration/v1/sites/{SITE}/firewall/zones");
    Mock::given(method("GET"))
        .and(path(zones_path.clone()))
        .and(query_param("offset", "0"))
        .and(query_param("limit", MAX_PAGE_SIZE.to_string()))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(0, 3, vec![zone(1), zone(2)])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(zones_path))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(2, 3, vec![zone(3)])))
        .expect(1)
        .mount(&server)
        .await;

    let client = client(&server).await;
    let site: uuid::Uuid = SITE.parse().unwrap();
    let zones = client
        .collect_all(op::GetFirewallZones {
            site_id: site,
            query: Default::default(),
        })
        .await
        .unwrap();
    let names: Vec<_> = zones.iter().map(|z| z.name.as_str()).collect();
    assert_eq!(names, ["zone-1", "zone-2", "zone-3"]);
}

#[tokio::test]
async fn documented_error_body_becomes_api_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/proxy/network/integration/v1/sites"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "statusCode": 401,
            "statusName": "UNAUTHORIZED",
            "message": "Invalid API key",
            "requestPath": "/v1/sites",
            "timestamp": "2026-01-01T00:00:00Z"
        })))
        .mount(&server)
        .await;

    let err = client(&server).await.sites().await.unwrap_err();
    assert!(err.is_unauthorized(), "{err}");
    assert!(
        matches!(&err, Error::Api { body, .. } if body.message.as_deref() == Some("Invalid API key"))
    );
    assert_eq!(
        err.to_string(),
        "401 Unauthorized: UNAUTHORIZED: Invalid API key"
    );
}

#[tokio::test]
async fn single_site_console_needs_no_site_name() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/proxy/network/integration/v1/sites"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            0,
            1,
            vec![json!({"id": SITE, "internalReference": "default", "name": "Home"})],
        )))
        .mount(&server)
        .await;

    let client = client(&server).await;
    assert_eq!(client.site(None).await.unwrap().name, "Home");
    assert_eq!(client.site(Some("default")).await.unwrap().name, "Home");
    let err = client.site(Some("other")).await.unwrap_err();
    assert!(matches!(err, Error::Config(_)), "{err}");
}

#[tokio::test]
async fn ordering_uses_query_parameters() {
    const SRC: &str = "11111111-1111-4111-8111-111111111111";
    const DST: &str = "22222222-2222-4222-8222-222222222222";
    const FIRST: &str = "33333333-3333-4333-8333-333333333333";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/proxy/network/integration/v1/sites/{SITE}/firewall/policies/ordering"
        )))
        .and(query_param("sourceFirewallZoneId", SRC))
        .and(query_param("destinationFirewallZoneId", DST))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "orderedFirewallPolicyIds": {
                "beforeSystemDefined": [FIRST],
                "afterSystemDefined": []
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = client(&server).await;
    let ordering = client
        .execute(op::GetFirewallPolicyOrdering {
            site_id: SITE.parse().unwrap(),
            source_firewall_zone_id: SRC.parse().unwrap(),
            destination_firewall_zone_id: DST.parse().unwrap(),
        })
        .await
        .unwrap();
    let ids = ordering.ordered_firewall_policy_ids;
    assert_eq!(
        ids.before_system_defined,
        [FIRST.parse::<uuid::Uuid>().unwrap()]
    );
    assert!(ids.after_system_defined.is_empty());
}

#[tokio::test]
async fn a_503_on_get_is_retried_once_then_succeeds() {
    let server = MockServer::start().await;
    let info_path = "/proxy/network/integration/v1/info";
    Mock::given(method("GET"))
        .and(path(info_path))
        .respond_with(ResponseTemplate::new(503).set_body_json(error_body(503, "UNAVAILABLE")))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(info_path))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"applicationVersion": "10.1.0"})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let metrics = Families::default().module("t");
    let client = client_with(&server, Some(fast_retry()), Some(metrics.clone())).await;
    client.info().await.unwrap();

    let text = exposition(&metrics);
    for series in [
        r#"retries_total{module="t",method="GET",path="getInfo"} 1"#,
        r#"request_duration_seconds_count{module="t",method="GET",path="getInfo",status_code="503"} 1"#,
        r#"request_duration_seconds_count{module="t",method="GET",path="getInfo",status_code="200"} 1"#,
    ] {
        assert!(text.contains(series), "missing {series} in:\n{text}");
    }
}

#[tokio::test]
async fn a_500_on_post_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(zones_path()))
        .respond_with(ResponseTemplate::new(500).set_body_json(error_body(500, "INTERNAL")))
        .expect(1)
        .mount(&server)
        .await;

    let client = client_with(&server, Some(fast_retry()), None).await;
    let err = client
        .execute(op::CreateFirewallZone {
            site_id: SITE.parse().unwrap(),
            body: new_zone(),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Api { status, .. } if status.as_u16() == 500),
        "{err}"
    );
}

#[tokio::test]
async fn a_429_is_not_retried_and_carries_retry_after() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/proxy/network/integration/v1/info"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "7")
                .set_body_json(error_body(429, "TOO_MANY_REQUESTS")),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = client_with(&server, Some(fast_retry()), None).await;
    let err = client.info().await.unwrap_err();
    assert!(err.is_rate_limited(), "{err}");
    assert_eq!(err.retry_after(), Some(Duration::from_secs(7)));
}

#[tokio::test]
async fn a_connection_refused_is_transport_after_retries() {
    // A port that was just free: bind, note the address, release it.
    let addr = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let metrics = Families::default().module("t");
    let client = Client::builder(
        ConsoleAddress::parse(&format!("http://{addr}")).unwrap(),
        ApiKey::try_new("test-key").unwrap(),
    )
    .retry(fast_retry())
    .metrics(metrics.clone())
    .timeout(Duration::from_secs(5))
    .build()
    .unwrap();

    let err = client.info().await.unwrap_err();
    assert!(matches!(err, Error::Transport(_)), "{err}");

    let text = exposition(&metrics);
    for line in [
        r#"retries_total{module="t",method="GET",path="getInfo"} 2"#,
        r#"request_duration_seconds_count{module="t",method="GET",path="getInfo",status_code="error"} 3"#,
    ] {
        assert!(text.contains(line), "missing {line} in:\n{text}");
    }
}

#[tokio::test]
async fn delete_accepts_an_empty_204_and_decode_failures_keep_the_body() {
    const ID: &str = "44444444-4444-4444-8444-444444444444";
    let server = MockServer::start().await;
    let zone_path = format!("{}/{ID}", zones_path());
    Mock::given(method("DELETE"))
        .and(path(zone_path.clone()))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(zone_path))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id": 5}"#))
        .expect(1)
        .mount(&server)
        .await;

    let client = client(&server).await;
    let site = SITE.parse().unwrap();
    let id = ID.parse().unwrap();
    client
        .execute(op::DeleteFirewallZone {
            site_id: site,
            firewall_zone_id: id,
        })
        .await
        .unwrap();
    let err = client
        .execute(op::GetFirewallZone {
            site_id: site,
            firewall_zone_id: id,
        })
        .await
        .unwrap_err();
    match err {
        Error::Decode(bytes, _) => assert_eq!(bytes.as_ref(), b"{\"id\": 5}"),
        other => panic!("expected a decode error, got {other}"),
    }
}

#[tokio::test]
async fn the_metrics_path_label_is_the_operation_id_never_the_url() {
    const ID: &str = "55555555-5555-4555-8555-555555555555";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/proxy/network/integration/v1/sites/{SITE}/networks/{ID}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "default": false,
            "enabled": true,
            "id": ID,
            "management": "GATEWAY",
            "metadata": { "origin": "USER_DEFINED" },
            "name": "lan",
            "vlanId": 10
        })))
        .expect(1)
        .mount(&server)
        .await;

    let metrics = Families::default().module("t");
    let client = client_with(&server, None, Some(metrics.clone())).await;
    client
        .execute(op::GetNetworkDetails {
            site_id: SITE.parse().unwrap(),
            network_id: ID.parse().unwrap(),
        })
        .await
        .unwrap();

    let text = exposition(&metrics);
    assert!(text.contains(r#"path="getNetworkDetails""#), "{text}");
    assert!(!text.contains(ID), "{text}");
}

#[tokio::test]
async fn the_api_key_is_sent_on_post_too() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(zones_path()))
        .and(header("x-api-key", "test-key"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": "66666666-6666-4666-8666-666666666666",
            "name": "z",
            "networkIds": [],
            "metadata": { "origin": "USER_DEFINED" }
        })))
        .expect(1)
        .mount(&server)
        .await;

    client(&server)
        .await
        .execute(op::CreateFirewallZone {
            site_id: SITE.parse().unwrap(),
            body: new_zone(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_unit_response_ignores_a_body() {
    const ID: &str = "77777777-7777-4777-8777-777777777777";
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path(format!("{}/{ID}", zones_path())))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;

    client(&server)
        .await
        .execute(op::DeleteFirewallZone {
            site_id: SITE.parse().unwrap(),
            firewall_zone_id: ID.parse().unwrap(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_empty_body_on_a_typed_response_is_a_decode_error() {
    const ID: &str = "88888888-8888-4888-8888-888888888888";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{}/{ID}", zones_path())))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let err = client(&server)
        .await
        .execute(op::GetFirewallZone {
            site_id: SITE.parse().unwrap(),
            firewall_zone_id: ID.parse().unwrap(),
        })
        .await
        .unwrap_err();
    match err {
        Error::Decode(bytes, _) => assert!(bytes.is_empty(), "{bytes:?}"),
        other => panic!("expected a decode error, got {other}"),
    }
}

#[tokio::test]
async fn a_503_on_patch_is_retried() {
    const ID: &str = "99999999-9999-4999-8999-999999999999";
    const ZONE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let server = MockServer::start().await;
    let policy_path = format!("/proxy/network/integration/v1/sites/{SITE}/firewall/policies/{ID}");
    Mock::given(method("PATCH"))
        .and(path(policy_path.clone()))
        .respond_with(ResponseTemplate::new(503).set_body_json(error_body(503, "UNAVAILABLE")))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(policy_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": ID,
            "metadata": { "origin": "USER_DEFINED" },
            "name": "p",
            "index": 10000,
            "enabled": true,
            "loggingEnabled": true,
            "reportFlowEnabled": false,
            "action": { "type": "ALLOW", "allowReturnTraffic": true },
            "ipProtocolScope": { "ipVersion": "IPV4_AND_IPV6" },
            "source": { "zoneId": ZONE },
            "destination": { "zoneId": ZONE }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = client_with(&server, Some(fast_retry()), None).await;
    let policy = client
        .execute(op::PatchFirewallPolicy {
            site_id: SITE.parse().unwrap(),
            firewall_policy_id: ID.parse().unwrap(),
            body: types::PatchFirewallPolicy {
                logging_enabled: Some(true),
                report_flow_enabled: None,
            },
        })
        .await
        .unwrap();
    assert!(policy.logging_enabled);
}
