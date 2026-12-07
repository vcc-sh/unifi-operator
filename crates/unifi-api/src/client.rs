//! Connection setup (base URL, API key header, TLS options, retries, metrics) and the one
//! request path every operation goes through.

use std::{fmt, str::FromStr, time::Duration};

use expunge::Expunge;
use reqwest::{
    Method, Url,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use reqwest_metered::{Metrics, RouteLabel};
use reqwest_middleware::ClientWithMiddleware;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Operation, Result,
    error::{Error, retry_after},
    op,
    operation::{Decode, Encode},
    retry::{RetryConfig, stacks},
    types::{ApplicationInfo, SiteOverview},
};

/// Path prefix under which the console serves the Integration API.
pub const INTEGRATION_PATH: &str = "/proxy/network/integration";
/// Timeout of one request attempt when the builder is not given one; see
/// [`ClientBuilder::timeout`].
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

/// A connected client: the console's base URL and two middleware stacks over one
/// `reqwest::Client`, one that retries transient failures and one that sends once (for `POST`).
/// Cloning is cheap and shares the connection pool.
#[derive(Clone, Debug)]
pub struct Client {
    retrying: ClientWithMiddleware,
    direct: ClientWithMiddleware,
    base: Url,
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
            retry: RetryConfig::default(),
            metrics: None,
        }
    }

    /// Base URL requests are sent to, including the integration path.
    pub fn base_url(&self) -> &str {
        self.base.as_str()
    }

    /// Send one request for `op`: the base URL plus [`Operation::path`] and
    /// [`Operation::query`], with [`Operation::body`] as JSON.
    ///
    /// The generated `path()` interpolates the parameters into the template and `execute`
    /// splits the result on `/`. That is safe because `build.rs` admits only `Uuid` and `i32`
    /// path parameters, whose text contains no `/` or reserved character, and panics at build
    /// time on anything else.
    /// The metrics route label is the `operationId`, never the URL.
    ///
    /// `POST` goes through the stack without retries, so a create is never sent twice by the
    /// transport; every other method may be retried. A non-success status becomes
    /// [`Error::Api`] or [`Error::Unexpected`]. A success body is read by the response type's
    /// [`Decode`](crate::Decode): `()` ignores whatever arrives, and a typed response that does
    /// not decode, an empty body included, is [`Error::Decode`].
    pub async fn execute<O: Operation>(&self, op: O) -> Result<O::Response> {
        let mut url = self.base.clone();
        let path = op.path();
        url.path_segments_mut()
            .map_err(|()| {
                Error::Config(format!("console address {} cannot carry a path", self.base))
            })?
            .pop_if_empty()
            .extend(path.trim_start_matches('/').split('/'));
        let query = op.query();
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let client = if O::METHOD == Method::POST {
            &self.direct
        } else {
            &self.retrying
        };
        let mut request = client
            .request(O::METHOD, url)
            .with_extension(RouteLabel(O::ID));
        if let Some(json) = op.body().encode()? {
            request = request
                .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
                .body(json);
        }
        let response = request.send().await.map_err(Error::from_middleware)?;
        let status = response.status();
        if !status.is_success() {
            let retry_after = retry_after(response.headers());
            let body = response.bytes().await.map_err(Error::Transport)?;
            return Err(Error::from_response(status, retry_after, body));
        }
        let body = response.bytes().await.map_err(Error::Transport)?;
        O::Response::decode(body)
    }

    /// The Network application version.
    pub async fn info(&self) -> Result<ApplicationInfo> {
        self.execute(op::GetInfo).await
    }

    /// Every site on the console. Most consoles have exactly one.
    pub async fn sites(&self) -> Result<Vec<SiteOverview>> {
        self.collect_all(op::GetSiteOverviewPage {
            query: Default::default(),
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
    retry: RetryConfig,
    metrics: Option<Metrics>,
}

impl ClientBuilder {
    /// Trust the console's certificate without verification. Consoles ship a self-signed
    /// certificate; prefer installing a trusted one, or pin it in a custom `reqwest::Client`
    /// passed to [`ClientBuilder::build_with`].
    pub fn accept_invalid_certs(mut self, yes: bool) -> Self {
        self.accept_invalid_certs = yes;
        self
    }

    /// Timeout of one attempt, from connecting to the last byte of the response body. It is not
    /// a bound on the whole call: a request that is retried (see [`RetryConfig`]) may wait this
    /// long on every attempt, plus the backoff between them. With the defaults (30 s, two
    /// retries) one `execute` can take just over 90 s.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// `User-Agent` header value.
    pub fn user_agent(mut self, value: impl Into<String>) -> Self {
        self.user_agent = value.into();
        self
    }

    /// Retries for requests other than `POST`; [`RetryConfig::default`] unless set.
    pub fn retry(mut self, retry: RetryConfig) -> Self {
        self.retry = retry;
        self
    }

    /// Record every request attempt, retries included, through `metrics` (a handle from
    /// `reqwest_metered::Families::module`). Without it nothing is recorded.
    pub fn metrics(mut self, metrics: Metrics) -> Self {
        self.metrics = Some(metrics);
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
        let (retrying, direct) = stacks(http, &self.retry, self.metrics.as_ref());
        Client {
            retrying,
            direct,
            base: self.console.0,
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
