//! `WifiBroadcast`: A WiFi network (SSID) and its security configuration. Passphrases come from
//! Secrets through `passphraseSecretRef`; status redacts them.

use unifi_api::types;

use crate::{crd::managed::managed_kind, kinds::crud_external};

managed_kind! {
    /// A WiFi network (SSID) and its security configuration. Passphrases come from Secrets through
    /// `passphraseSecretRef`; status redacts them.
    kind: WifiBroadcast = "WifiBroadcast",
    plural: "wifibroadcasts",
    shortname: "uwifi",
    spec: WifiBroadcastSpec,
    status: WifiBroadcastStatus = "WifiBroadcastStatus",
    params: types::SpecWifiBroadcastCreateOrUpdate,
}

crud_external! {
    WifiBroadcast,
    body: types::WifiBroadcastCreateOrUpdate,
    get: get_wifi_broadcast_details(wifi_broadcast_id),
    create: create_wifi_broadcast,
    update: update_wifi_broadcast,
    delete: delete_wifi_broadcast,
    list: get_wifi_broadcast_page,
}
