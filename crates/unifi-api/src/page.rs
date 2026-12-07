//! Pagination over the API's `{offset, limit, count, totalCount, data}` envelopes.

use std::future::Future;

use crate::{Client, Operation, Paged, Result, types};

/// Largest `limit` the API accepts.
pub const MAX_PAGE_SIZE: i32 = 200;

/// The parts of one page that pagination needs.
#[derive(Debug)]
pub struct PageParts<T> {
    pub items: Vec<T>,
    /// The offset the console applied, echoed from the request.
    pub offset: i64,
    pub total: i64,
}

/// Implemented for every generated page type.
pub trait Page {
    type Item;
    fn into_parts(self) -> PageParts<Self::Item>;
}

macro_rules! pages {
    ($($page:ident => $item:ident),+ $(,)?) => {
        $(
            impl Page for types::$page {
                type Item = types::$item;
                fn into_parts(self) -> PageParts<Self::Item> {
                    PageParts {
                        items: self.data,
                        offset: self.offset,
                        total: self.total_count,
                    }
                }
            }
        )+
    };
}

pages! {
    AdoptedDeviceOverviewPage => AdoptedDeviceOverview,
    ClientOverviewPage => ClientOverview,
    CountryDefinitionPage => CountryDefinition,
    DevicePendingAdoptionPage => DevicePendingAdoption,
    DpiApplicationPage => DpiApplication,
    DpiCategoryPage => DpiCategory,
    FirewallPolicyPage => FirewallPolicy,
    FirewallZonesPage => FirewallZone,
    HotspotGuestPage => HotspotGuest,
    HotspotVoucherDetailPage => HotspotVoucherDetails,
    IntegrationAclRulePageDto => AclRuleObject,
    IntegrationDeviceTagPageDto => DeviceTag,
    IntegrationDnsPolicyPageDto => DnsPolicy,
    IntegrationLagPageDto => LagDetails,
    IntegrationMcLagDomainDtoPageDto => IntegrationMcLagDomainDto,
    IntegrationSiteToSiteVpnTunnelOverviewPageDto => SiteToSiteVpnTunnelOverview,
    IntegrationSwitchStackDtoPageDto => IntegrationSwitchStackDto,
    IntegrationVpnServerOverviewPageDto => VpnServerOverview,
    IntegrationWifiBroadcastPageDto => WifiBroadcastOverview,
    NetworkOverviewPage => NetworkOverview,
    RadiusProfileOverviewPage => RadiusProfileOverview,
    SiteOverviewPage => SiteOverview,
    TrafficMatchingListsPage => TrafficMatchingList,
    WanOverviewPage => WanOverview,
}

impl Client {
    /// Every item of a paged operation: `op` is sent once per page at [`MAX_PAGE_SIZE`], in
    /// sequence, until `totalCount` items have been seen. Its other parameters (a filter, say)
    /// are kept on every page.
    ///
    /// Every page must echo the offset that was asked for: a console that ignored it would hand
    /// back the first page again and again, and the result would hold each object several times.
    /// That is reported as [`Error::Pagination`](crate::Error::Pagination) instead.
    ///
    /// ```no_run
    /// # async fn demo(client: &unifi_api::Client, site_id: uuid::Uuid) -> unifi_api::Result<()> {
    /// use unifi_api::op;
    ///
    /// let info = client.execute(op::GetInfo).await?;
    /// let zones = client
    ///     .collect_all(op::GetFirewallZones { site_id, query: Default::default() })
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn collect_all<O>(&self, op: O) -> Result<Vec<<O::Response as Page>::Item>>
    where
        O: Operation + Paged + Clone,
        O::Response: Page,
    {
        walk(|offset, limit| self.execute(op.clone().page(offset, limit))).await
    }
}

/// Fetch every page. `fetch(offset, limit)` performs one request; pages are requested in
/// sequence at [`MAX_PAGE_SIZE`] until `totalCount` items have been seen, and each must echo the
/// offset it was asked for.
async fn walk<P, F, Fut>(mut fetch: F) -> Result<Vec<P::Item>>
where
    P: Page,
    F: FnMut(i32, i32) -> Fut,
    Fut: Future<Output = Result<P>>,
{
    let mut items = Vec::new();
    let mut offset: i32 = 0;
    loop {
        let page = fetch(offset, MAX_PAGE_SIZE).await?.into_parts();
        if page.offset != i64::from(offset) {
            return Err(crate::Error::Pagination {
                requested: i64::from(offset),
                echoed: page.offset,
            });
        }
        let got = page.items.len();
        items.extend(page.items);
        if got == 0 || i64::from(offset) + got as i64 >= page.total {
            return Ok(items);
        }
        offset = i32::try_from(items.len())
            .map_err(|_| crate::Error::InvalidRequest("pagination offset exceeds i32".into()))?;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    struct Fake(Vec<u32>, i64, i64);
    impl Page for Fake {
        type Item = u32;
        fn into_parts(self) -> PageParts<u32> {
            PageParts {
                items: self.0,
                offset: self.1,
                total: self.2,
            }
        }
    }

    fn block<T>(f: impl Future<Output = T>) -> T {
        futures::executor::block_on(f)
    }

    #[test]
    fn walks_until_total_is_reached() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let all: Vec<u32> = block(walk(|offset, limit| {
            calls.lock().unwrap().push((offset, limit));
            let items: Vec<u32> = (offset as u32..(offset as u32 + 3).min(7)).collect();
            async move { Ok(Fake(items, offset.into(), 7)) }
        }))
        .unwrap();
        assert_eq!(all, (0..7).collect::<Vec<_>>());
        assert_eq!(*calls.lock().unwrap(), vec![(0, 200), (3, 200), (6, 200)]);
    }

    #[test]
    fn stops_on_empty_page_even_if_total_lies() {
        let all: Vec<u32> = block(walk(|_, _| async { Ok(Fake(vec![], 0, 1_000)) })).unwrap();
        assert!(all.is_empty());
    }

    #[test]
    fn a_console_that_ignores_the_offset_is_an_error_not_duplicates() {
        let result: Result<Vec<u32>> = block(walk(|_, _| async { Ok(Fake(vec![1, 2, 3], 0, 9)) }));
        assert!(
            matches!(
                result,
                Err(crate::Error::Pagination {
                    requested: 3,
                    echoed: 0
                })
            ),
            "{result:?}"
        );
    }
}
