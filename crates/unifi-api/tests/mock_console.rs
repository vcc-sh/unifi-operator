//! The generated client against a fake console: authentication header, pagination, error body.

use serde_json::json;
use unifi_api::{ApiKey, ApiResponse, Client, ConsoleAddress, Error, MAX_PAGE_SIZE, collect_all};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param},
};

const SITE: &str = "7a1f8a2e-5a5f-4a53-9e1a-0c5d2a1b3c4d";

async fn client(server: &MockServer) -> Client {
    Client::builder(
        ConsoleAddress::parse(&server.uri()).unwrap(),
        ApiKey::try_new("test-key").unwrap(),
    )
    .build()
    .unwrap()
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
    let zones = collect_all(|offset, limit| {
        client
            .raw()
            .get_firewall_zones()
            .site_id(site)
            .offset(offset)
            .limit(limit)
            .send()
            .api()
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
