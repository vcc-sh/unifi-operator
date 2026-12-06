//! Connection setup: base URL, API key header, TLS options.

use std::time::Duration;

use expunge::Expunge;
use progenitor_client::ClientInfo;
use reqwest::header::{ACCEPT, HeaderMap, HeaderName, HeaderValue};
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

/// An Integration API key. Surrounding whitespace is trimmed. `Debug` prints `<expunged>`,
/// [`Expunge::expunge`] replaces the key, and the memory is zeroized on drop (the `Expunge`
/// derive moves the field out, so the drop guard sits on the field rather than the struct).
#[derive(Clone, Expunge)]
pub struct ApiKey(#[expunge(as = Zeroizing::new("<expunged>".to_string()))] Zeroizing<String>);

impl ApiKey {
    pub fn new(key: impl AsRef<str>) -> Self {
        Self(Zeroizing::new(key.as_ref().trim().to_string()))
    }

    fn header_value(&self) -> Result<HeaderValue> {
        let mut value = HeaderValue::from_str(&self.0)
            .map_err(|_| Error::Config("API key contains invalid header characters".into()))?;
        value.set_sensitive(true);
        Ok(value)
    }
}

impl From<String> for ApiKey {
    fn from(key: String) -> Self {
        Self::new(key)
    }
}

impl From<&str> for ApiKey {
    fn from(key: &str) -> Self {
        Self::new(key)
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
    /// Start configuring a connection. `console` is the console's address (`https://10.0.0.1`
    /// or `https://console.example.net`); the integration path is appended when missing.
    pub fn builder(console: impl Into<String>, api_key: impl Into<ApiKey>) -> ClientBuilder {
        ClientBuilder {
            console: console.into(),
            api_key: api_key.into(),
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
    console: String,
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
    pub fn base_url(&self) -> Result<String> {
        let console = self.console.trim().trim_end_matches('/');
        if console.is_empty() {
            return Err(Error::Config("console address is empty".into()));
        }
        let with_scheme = if console.contains("://") {
            console.to_string()
        } else {
            format!("https://{console}")
        };
        Ok(if with_scheme.ends_with(INTEGRATION_PATH) {
            with_scheme
        } else {
            format!("{with_scheme}{INTEGRATION_PATH}")
        })
    }

    /// Build with a `reqwest::Client` configured from this builder.
    pub fn build(self) -> Result<Client> {
        let http = reqwest::Client::builder()
            .default_headers(self.default_headers()?)
            .user_agent(&self.user_agent)
            .timeout(self.timeout)
            .danger_accept_invalid_certs(self.accept_invalid_certs)
            .build()
            .map_err(Error::Transport)?;
        self.build_with(http)
    }

    /// Build on a caller-supplied `reqwest::Client` (custom roots, proxies, tracing). The API
    /// key header is still required: use [`ClientBuilder::default_headers`] when assembling it.
    pub fn build_with(self, http: reqwest::Client) -> Result<Client> {
        let base = self.base_url()?;
        Ok(Client {
            inner: generated::Client::new_with_client(&base, http),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builder(console: &str) -> ClientBuilder {
        Client::builder(console, "k")
    }

    #[test]
    fn base_url_appends_integration_path() {
        assert_eq!(
            builder("https://10.0.0.1").base_url().unwrap(),
            "https://10.0.0.1/proxy/network/integration"
        );
        assert_eq!(
            builder("10.0.0.1/").base_url().unwrap(),
            "https://10.0.0.1/proxy/network/integration"
        );
        assert_eq!(
            builder("https://c.example.net/proxy/network/integration")
                .base_url()
                .unwrap(),
            "https://c.example.net/proxy/network/integration"
        );
    }

    #[test]
    fn empty_console_is_rejected() {
        assert!(matches!(builder("  ").base_url(), Err(Error::Config(_))));
    }

    #[test]
    fn api_key_header_is_sensitive() {
        let headers = builder("h").default_headers().unwrap();
        let key = headers.get("x-api-key").unwrap();
        assert!(key.is_sensitive());
        assert_eq!(key, "k");
        assert_eq!(headers.get(ACCEPT).unwrap(), "application/json");
    }

    #[test]
    fn debug_hides_api_key() {
        let shown = format!("{:?}", Client::builder("h", "topsecret"));
        assert!(!shown.contains("topsecret"), "{shown}");
        assert_eq!(format!("{:?}", ApiKey::new(" topsecret ")), "<expunged>");
        assert_eq!(ApiKey::new(" k\n").header_value().unwrap(), "k");
    }

    #[test]
    fn expunged_key_is_replaced() {
        let key = ApiKey::new("topsecret").expunge();
        assert_eq!(key.header_value().unwrap(), "<expunged>");
    }
}
