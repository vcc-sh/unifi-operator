//! The shape every generated operation in [`crate::op`] has.
//!
//! `build.rs` emits one struct per operation of the vendored OpenAPI document, carrying the
//! operation's path and query parameters as fields and, where the operation takes one, its
//! request body. The traits here are what a client needs to send any of them.

use bytes::Bytes;
use serde::{Serialize, de::DeserializeOwned};

use crate::{Error, Result};

/// One operation of the UniFi Network API: where it lives, what it sends and what it answers.
///
/// The trait is open: a caller may implement it to describe an operation the vendored document
/// lacks. Its body and response types implement [`Encode`] and [`Decode`]; `()` stands for no
/// body on either side.
pub trait Operation {
    /// The document's `operationId`.
    const ID: &'static str;
    /// The HTTP method.
    const METHOD: reqwest::Method;
    /// The request body, `()` for an operation that sends none.
    type Body: Encode;
    /// The 2xx response body, `()` for an operation that answers with none.
    type Response: Decode;

    /// The path with every parameter filled in, leading slash, without the base URL
    /// (`/v1/sites/<uuid>/networks`).
    fn path(&self) -> String;

    /// The query parameters that are set, as (document name, value) pairs.
    fn query(&self) -> Vec<(&'static str, String)>;

    /// The request body; `&()` for an operation that sends none.
    fn body(&self) -> &Self::Body;
}

/// What an [`Operation::Body`] puts on the wire.
///
/// Every generated body type has an empty `impl Encode`, which sends it as JSON; `()` sends
/// nothing. A hand-written operation's body type needs the same one-line impl.
pub trait Encode: Serialize {
    /// The encoded body with its `Content-Type`, `None` when the request carries none.
    fn encode(&self) -> Result<Option<Vec<u8>>> {
        serde_json::to_vec(self)
            .map(Some)
            .map_err(|e| Error::InvalidRequest(format!("request body: {e}")))
    }
}

impl Encode for () {
    fn encode(&self) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// How an [`Operation::Response`] is read from a 2xx body.
///
/// Every generated response type has an empty `impl Decode`, which decodes it from JSON and
/// makes an undecodable body, an empty one included, an [`Error::Decode`]; `()` ignores the body.
/// A hand-written operation's response type needs the same one-line impl.
pub trait Decode: DeserializeOwned {
    /// Decode the response body.
    fn decode(body: Bytes) -> Result<Self> {
        serde_json::from_slice(&body).map_err(|e| Error::Decode(body, e))
    }
}

impl Decode for () {
    fn decode(_body: Bytes) -> Result<Self> {
        Ok(())
    }
}

/// An operation that returns one page of a list, selected by `offset` and `limit`.
pub trait Paged: Sized {
    /// This operation asking for `limit` items starting at `offset`; every other parameter is
    /// kept.
    fn page(self, offset: i32, limit: i32) -> Self;
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use reqwest::Method;
    use uuid::Uuid;

    use super::{Decode, Encode, Operation, Paged};
    use crate::{Error, Secret, op, types};

    const S: Uuid = Uuid::from_u128(1);
    const R: Uuid = Uuid::from_u128(2);
    const N: Uuid = Uuid::from_u128(3);
    const A: Uuid = Uuid::from_u128(4);
    const B: Uuid = Uuid::from_u128(5);

    #[test]
    fn every_operation_in_the_document_has_a_struct() {
        assert_eq!(op::OPERATION_IDS.len(), 79);
    }

    #[test]
    fn path_renders_in_template_order_not_parameter_order() {
        let o = op::DeleteAclRule {
            site_id: S,
            acl_rule_id: R,
        };
        assert_eq!(o.path(), format!("/v1/sites/{S}/acl-rules/{R}"));
        assert_eq!(<op::DeleteAclRule as Operation>::ID, "deleteAclRule");
        assert_eq!(<op::DeleteAclRule as Operation>::METHOD, Method::DELETE);
        answers_with_nothing::<op::DeleteAclRule>();
    }

    fn answers_with_nothing<O: Operation<Response = ()>>() {}
    fn sends_nothing<O: Operation<Body = ()>>() {}

    #[test]
    fn a_unit_response_decodes_from_any_body() {
        assert!(matches!(
            <() as Decode>::decode(Bytes::from_static(b"")),
            Ok(())
        ));
        assert!(matches!(
            <() as Decode>::decode(Bytes::from_static(b"not json")),
            Ok(())
        ));
    }

    #[test]
    fn a_typed_response_rejects_an_empty_body() {
        let err = types::NetworkOverviewPage::decode(Bytes::new()).unwrap_err();
        assert!(matches!(err, Error::Decode(body, _) if body.is_empty()));
    }

    #[test]
    fn secret_valued_fields_are_secrets_and_debug_redacted() {
        fn wpa2(
            d: types::IntegrationWifiWpa2PersonalSecurityConfigurationDetailDto,
        ) -> Option<Secret> {
            d.passphrase
        }
        fn hotspot(p: types::HotspotGuestPersonalWiFiPassword) -> Option<Secret> {
            p.password
        }
        fn spec(d: types::SpecIntegrationWifiPresharedKeyDto) -> Option<Secret> {
            d.passphrase
        }
        let _ = (wpa2, hotspot, spec);
        let key = types::IntegrationWifiPresharedKeyDto {
            network: types::IntegrationWifiNativeNetworkDto {
                type_: types::IntegrationWifiNativeNetworkDtoType::Native,
            }
            .into(),
            passphrase: Secret::new("hunter2"),
        };
        let shown = format!("{key:?}");
        assert!(shown.contains("passphrase: <expunged>"), "{shown}");
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    #[test]
    fn a_unit_body_encodes_to_nothing() {
        assert!(matches!(().encode(), Ok(None)));
        sends_nothing::<op::GetNetworksOverviewPage>();
        sends_nothing::<op::DeleteAclRule>();
    }

    #[test]
    fn a_typed_body_encodes_as_json() {
        let body = types::CreateOrUpdateFirewallZone {
            name: "lab".into(),
            network_ids: vec![N],
        };
        let json = body.encode().unwrap().expect("a body");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&json).unwrap(),
            serde_json::json!({"name": "lab", "networkIds": [N]})
        );
        let o = op::CreateFirewallZone { site_id: S, body };
        assert_eq!(o.body().encode().unwrap().expect("a body"), json);
    }

    #[test]
    fn an_all_none_page_query_sends_nothing() {
        let o = op::GetNetworksOverviewPage {
            site_id: S,
            query: op::PageQuery::default(),
        };
        assert!(o.query().is_empty());
    }

    #[test]
    fn page_sets_offset_and_limit_only() {
        let o = op::GetNetworksOverviewPage {
            site_id: S,
            query: op::PageQuery {
                filter: Some("x".into()),
                ..Default::default()
            },
        }
        .page(0, 25);
        assert_eq!(
            o.query(),
            vec![
                ("offset", "0".to_string()),
                ("limit", "25".to_string()),
                ("filter", "x".to_string())
            ]
        );
    }

    #[test]
    fn required_query_parameters_are_fields() {
        let o = op::GetFirewallPolicyOrdering {
            site_id: S,
            source_firewall_zone_id: A,
            destination_firewall_zone_id: B,
        };
        assert_eq!(
            o.query(),
            vec![
                ("sourceFirewallZoneId", A.to_string()),
                ("destinationFirewallZoneId", B.to_string())
            ]
        );
    }

    #[test]
    fn force_renders_only_when_set() {
        let o = op::DeleteNetwork {
            site_id: S,
            network_id: N,
            query: op::ForceQuery { force: Some(true) },
        };
        assert_eq!(o.query(), vec![("force", "true".to_string())]);
    }

    #[test]
    fn an_unset_force_sends_nothing() {
        let o = op::DeleteNetwork {
            site_id: S,
            network_id: N,
            query: op::ForceQuery { force: None },
        };
        assert!(o.query().is_empty());
    }

    #[test]
    fn an_offset_limit_query_pages() {
        let o = op::GetWansOverviewPage {
            site_id: S,
            query: op::OffsetLimitQuery::default(),
        }
        .page(10, 50);
        assert_eq!(o.path(), format!("/v1/sites/{S}/wans"));
        assert_eq!(
            o.query(),
            vec![("offset", "10".to_string()), ("limit", "50".to_string())]
        );
    }

    #[test]
    fn a_zero_field_operation_is_a_unit_struct() {
        assert_eq!(op::GetInfo.path(), "/v1/info");
        assert!(op::GetInfo.query().is_empty());
    }

    #[test]
    fn operation_ids_are_sorted_by_path_then_method() {
        assert_eq!(op::OPERATION_IDS.first(), Some(&"getCountries"));
        let delete = op::OPERATION_IDS
            .iter()
            .position(|id| *id == "deleteAclRule");
        let get = op::OPERATION_IDS.iter().position(|id| *id == "getAclRule");
        let put = op::OPERATION_IDS
            .iter()
            .position(|id| *id == "updateAclRule");
        assert!(delete < get && get < put, "{delete:?} {get:?} {put:?}");
    }

    #[test]
    fn bodies_are_typed() {
        fn assert_body<O: Operation<Body = types::CreateOrUpdateNetwork>>() {}
        assert_body::<op::CreateNetwork>();
        assert_eq!(<op::CreateNetwork as Operation>::METHOD, Method::POST);
    }
}
