//! `WifiBroadcast`: A WiFi network (SSID) and its security configuration. Passphrases come from
//! Secrets through `passphraseSecretRef`; status redacts them.

use unifi_api::{op, types};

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
    id: wifi_broadcast_id,
    get: op::GetWifiBroadcastDetails,
    create: op::CreateWifiBroadcast,
    update: op::UpdateWifiBroadcast,
    delete: op::DeleteWifiBroadcast { query: Default::default() },
    list: op::GetWifiBroadcastPage,
}
