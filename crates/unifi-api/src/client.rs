//! Connection setup: base URL, API key header, TLS options.

use std::{fmt, str::FromStr, time::Duration};

use expunge::Expunge;
use progenitor_client::ClientInfo;
use reqwest::{
    Url,
    header::{ACCEPT, HeaderMap, HeaderName, HeaderValue},
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Result, collect_all,
    error::{ApiResponse, Error},
    generated,
    types::{ApplicationInfo, SiteOverview},
};

/// Path prefix under which the console serves the Integration API.
pub const INTEGRATION_PATH: &str = "/proxy/network/integration";
/// Request timeout applied when the builder is not given one.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

const API_KEY_HEADER: HeaderName = HeaderName::from_static("x-api-key");

/// An Integration API key: non-empty after trimming and valid as an HTTP header value, so a
/// client built from one cannot fail on its credentials. `Debug` prints `<expunged>`,
/// [`Expunge::expunge`] replaces the key, and the memory is zeroized on drop (the `Expunge`
/// derive moves the field out, so the drop guard sits on the field rather than the struct).
#[derive(Clone, Expunge)]
pub struct ApiKey(#[expunge(as = Zeroizing::new("<expunged>".to_string()))] Zeroizing<String>);

impl ApiKey {
    /// Trims surrounding whitespace (a key read from a file usually ends in a newline).
    pub fn try_new(key: impl AsRef<str>) -> Result<Self> {
        let key = key.as_ref().trim();
        if key.is_empty() {
            return Err(Error::Config("API key is empty".into()));
        }
        HeaderValue::from_str(key)
            .map_err(|_| Error::Config("API key contains invalid header characters".into()))?;
        Ok(Self(Zeroizing::new(key.to_string())))
    }

    fn header_value(&self) -> Result<HeaderValue> {
        let mut value = HeaderValue::from_str(&self.0)
            .map_err(|_| Error::Config("API key contains invalid header characters".into()))?;
        value.set_sensitive(true);
        Ok(value)
    }
}

impl FromStr for ApiKey {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::try_new(s)
    }
}

/// Where a UniFi Network console serves the Integration API. Built from the address an operator
/// writes down (`https://10.0.0.1`, `console.example.net:8443/`, or the full integration URL):
/// whitespace and trailing slashes are dropped, `https://` is assumed when no scheme is given,
/// and [`INTEGRATION_PATH`] is appended when missing. Anything that is not a URL after that is
/// rejected, so a [`Client`] built from one always has somewhere to send requests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConsoleAddress(Url);

impl ConsoleAddress {
    pub fn parse(address: &str) -> Result<Self> {
        let console = address.trim();
        if console.is_empty() {
            return Err(Error::Config("console address is empty".into()));
        }
        let (scheme, rest) = console.split_once("://").unwrap_or(("https", console));
        let rest = rest.trim_end_matches('/');
        let authority = rest.find('/').map_or(rest, |i| &rest[..i]);
        if authority.is_empty() {
            return Err(Error::Config(format!(
                "console address {address:?} has no host"
            )));
        }
        let full = if rest.ends_with(INTEGRATION_PATH) {
            format!("{scheme}://{rest}")
        } else {
            format!("{scheme}://{rest}{INTEGRATION_PATH}")
        };
        let url = Url::parse(&full)
            .map_err(|e| Error::Config(format!("console address {address:?}: {e}")))?;
        if url.host().is_none() {
            return Err(Error::Config(format!(
                "console address {address:?} has no host"
            )));
        }
        Ok(Self(url))
    }

    /// The URL requests are sent to, including the integration path.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for ConsoleAddress {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl fmt::Display for ConsoleAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A connected client. Wraps the generated client with the console's authentication and
/// exposes the few operations that need no site context; everything else is reached through
/// [`Client::raw`].
#[derive(Clone, Debug)]
pub struct Client {
    inner: generated::Client,
}

impl Client {
    /// Start configuring a connection.
    pub fn builder(console: ConsoleAddress, api_key: ApiKey) -> ClientBuilder {
        ClientBuilder {
            console,
            api_key,
            accept_invalid_certs: false,
            timeout: DEFAULT_TIMEOUT,
            user_agent: concat!("unifi-api/", env!("CARGO_PKG_VERSION")).to_string(),
        }
    }

    /// The generated client, for operations not wrapped here.
    pub fn raw(&self) -> &generated::Client {
        &self.inner
    }

    /// Base URL requests are sent to, including the integration path.
    pub fn base_url(&self) -> &str {
        self.inner.baseurl()
    }

    /// `GET /v1/info`: the Network application version.
    pub async fn info(&self) -> Result<ApplicationInfo> {
        self.inner.get_info().send().api().await
    }

    /// Every site on the console. Most consoles have exactly one.
    pub async fn sites(&self) -> Result<Vec<SiteOverview>> {
        collect_all(|offset, limit| {
            self.inner
                .get_site_overview_page()
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
    }

    /// The single site of a single-site console, or the site named `name`.
    pub async fn site(&self, name: Option<&str>) -> Result<SiteOverview> {
        let sites = self.sites().await?;
        match name {
            Some(name) => sites
                .into_iter()
                .find(|s| s.name == name || s.internal_reference == name)
                .ok_or_else(|| Error::Config(format!("no site named {name:?}"))),
            None => match <[SiteOverview; 1]>::try_from(sites) {
                Ok([site]) => Ok(site),
                Err(sites) => Err(Error::Config(format!(
                    "console has {} sites; name one: {}",
                    sites.len(),
                    sites
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))),
            },
        }
    }

    /// Id of the site chosen by [`Client::site`].
    pub async fn site_id(&self, name: Option<&str>) -> Result<Uuid> {
        self.site(name).await.map(|s| s.id)
    }
}

/// Configures and builds a [`Client`].
#[derive(Clone, Debug)]
pub struct ClientBuilder {
    console: ConsoleAddress,
    api_key: ApiKey,
    accept_invalid_certs: bool,
    timeout: Duration,
    user_agent: String,
}

impl ClientBuilder {
    /// Trust the console's certificate without verification. Consoles ship a self-signed
    /// certificate; prefer installing a trusted one, or pin it in a custom `reqwest::Client`
    /// passed to [`ClientBuilder::build_with`].
    pub fn accept_invalid_certs(mut self, yes: bool) -> Self {
        self.accept_invalid_certs = yes;
        self
    }

    /// Per-request timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// `User-Agent` header value.
    pub fn user_agent(mut self, value: impl Into<String>) -> Self {
        self.user_agent = value.into();
        self
    }

    /// Headers every request carries: the API key and `Accept: application/json`.
    pub fn default_headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(API_KEY_HEADER, self.api_key.header_value()?);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        Ok(headers)
    }

    /// The URL requests are sent to.
    pub fn base_url(&self) -> &str {
        self.console.as_str()
    }

    /// Build with a `reqwest::Client` configured from this builder. The address and key were
    /// checked when they were constructed; this fails only if the HTTP stack cannot be set up.
    pub fn build(self) -> Result<Client> {
        let http = reqwest::Client::builder()
            .default_headers(self.default_headers()?)
            .user_agent(&self.user_agent)
            .timeout(self.timeout)
            .danger_accept_invalid_certs(self.accept_invalid_certs)
            .build()
            .map_err(Error::Transport)?;
        Ok(self.build_with(http))
    }

    /// Build on a caller-supplied `reqwest::Client` (custom roots, proxies, tracing). The API
    /// key header is still required: use [`ClientBuilder::default_headers`] when assembling it.
    pub fn build_with(self, http: reqwest::Client) -> Client {
        Client {
            inner: generated::Client::new_with_client(self.base_url(), http),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console(address: &str) -> String {
        ConsoleAddress::parse(address).unwrap().to_string()
    }

    #[test]
    fn console_address_appends_integration_path() {
        assert_eq!(
            console("https://10.0.0.1"),
            "https://10.0.0.1/proxy/network/integration"
        );
        assert_eq!(
            console(" 10.0.0.1/ "),
            "https://10.0.0.1/proxy/network/integration"
        );
        assert_eq!(
            console("c.example.net:8443"),
            "https://c.example.net:8443/proxy/network/integration"
        );
        assert_eq!(
            console("http://c.example.net/proxy/network/integration"),
            "http://c.example.net/proxy/network/integration"
        );
    }

    #[test]
    fn console_address_rejects_non_urls() {
        for bad in [
            "",
            "  ",
            "https://",
            "https:// spaced host",
            "/proxy/network/integration",
        ] {
            assert!(
                matches!(ConsoleAddress::parse(bad), Err(Error::Config(_))),
                "{bad:?} was accepted"
            );
        }
    }

    #[test]
    fn api_key_is_trimmed_and_non_empty() {
        assert_eq!(
            ApiKey::try_new(" k\n").unwrap().header_value().unwrap(),
            "k"
        );
        assert!(matches!(ApiKey::try_new(" \n"), Err(Error::Config(_))));
        assert!(
            matches!(ApiKey::try_new("k\u{e9}y"), Err(Error::Config(_))),
            "non-ASCII"
        );
    }

    #[test]
    fn api_key_header_is_sensitive() {
        let builder = Client::builder(
            ConsoleAddress::parse("h").unwrap(),
            ApiKey::try_new("k").unwrap(),
        );
        let headers = builder.default_headers().unwrap();
        let key = headers.get("x-api-key").unwrap();
        assert!(key.is_sensitive());
        assert_eq!(key, "k");
        assert_eq!(headers.get(ACCEPT).unwrap(), "application/json");
    }

    #[test]
    fn debug_hides_api_key() {
        let builder = Client::builder(
            ConsoleAddress::parse("h").unwrap(),
            ApiKey::try_new("topsecret").unwrap(),
        );
        let shown = format!("{builder:?}");
        assert!(!shown.contains("topsecret"), "{shown}");
        assert_eq!(
            format!("{:?}", ApiKey::try_new("topsecret").unwrap()),
            "<expunged>"
        );
    }

    #[test]
    fn expunged_key_is_replaced() {
        let key = ApiKey::try_new("topsecret").unwrap().expunge();
        assert_eq!(key.header_value().unwrap(), "<expunged>");
    }
}
