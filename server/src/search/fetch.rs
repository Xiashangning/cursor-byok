//! Fetches and extracts web content.
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

#[cfg(test)]
use std::{collections::HashMap, sync::Arc};

use bytes::BytesMut;
use dom_smoothie::{Config, Readability, TextMode};
use futures_util::StreamExt;
use reqwest::{
    header::{ACCEPT, ACCEPT_LANGUAGE, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, USER_AGENT},
    redirect::Policy,
    Response,
};
use tokio::{net::lookup_host, time::timeout};
use url::{Host, Url};

use crate::store::Store;

use super::WorkspaceOutputLocation;

const MAX_RESPONSE_SIZE: usize = 5 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedPage {
    /// Final response URL, retained for extraction diagnostics. Tool results
    /// deliberately use the original request URL instead.
    pub url: String,
    pub markdown: String,
    /// Set only after a workspace writer has confirmed a new file.
    pub output_location: Option<WorkspaceOutputLocation>,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct FetchError {
    message: String,
    /// Only a timeout is an execution exception for the tool result flag;
    /// HTTP/DNS/content failures are returned error values.
    timed_out: bool,
}

impl FetchError {
    pub fn timed_out(&self) -> bool {
        self.timed_out
    }
}

#[derive(Clone)]
pub struct WebFetch {
    client: FetchClient,
}

#[derive(Clone)]
enum FetchClient {
    Managed(Store),
    Direct,
    #[cfg(test)]
    Mock(Arc<HashMap<String, Result<FetchedPage, String>>>),
}

impl WebFetch {
    pub fn built_in() -> Self {
        Self {
            client: FetchClient::Direct,
        }
    }

    pub fn managed(store: Store) -> Self {
        Self {
            client: FetchClient::Managed(store),
        }
    }

    #[cfg(test)]
    pub(crate) fn mocked(pages: HashMap<String, Result<FetchedPage, String>>) -> Self {
        Self {
            client: FetchClient::Mock(Arc::new(pages)),
        }
    }

    pub async fn fetch(&self, value: &str) -> Result<FetchedPage, FetchError> {
        #[cfg(test)]
        if let FetchClient::Mock(pages) = &self.client {
            return match pages.get(value) {
                Some(Ok(page)) => Ok(page.clone()),
                Some(Err(error)) => Err(failure(error.clone())),
                None => Err(failure("mock page is not registered")),
            };
        }
        // A previous WebFetch cannot point the model back at a server-local
        // cache: the client renders no such URL and the fetch has no cache
        // producer. Every URL stays on the normal public-fetch policy.
        timeout(FETCH_TIMEOUT, self.fetch_inner(value))
            .await
            .map_err(|_| timeout_failure("request timed out"))?
    }

    async fn fetch_inner(&self, value: &str) -> Result<FetchedPage, FetchError> {
        let url = parse_url(value)?;
        self.follow(self.request(&url).await?).await
    }

    async fn follow(&self, mut response: Response) -> Result<FetchedPage, FetchError> {
        for redirect in 0..=MAX_REDIRECTS {
            if response.status().is_redirection() {
                if redirect == MAX_REDIRECTS {
                    return Err(failure("too many redirects"));
                }
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| failure("redirect is missing Location"))?;
                let url = parse_url(
                    response
                        .url()
                        .join(location)
                        .map_err(|error| failure(format!("invalid redirect: {error}")))?
                        .as_str(),
                )?;
                // Every redirect goes through the exact same public-address
                // check and pinned direct connector as the initial request.
                response = self.request(&url).await?;
                continue;
            }
            if !response.status().is_success() {
                return Err(failure(format!("HTTP {}", response.status())));
            }
            return page(response).await;
        }
        unreachable!("redirect loop always returns")
    }

    async fn request(&self, url: &Url) -> Result<Response, FetchError> {
        // network::client_builder deliberately supports proxies, but reqwest's
        // CONNECT/SOCKS-remote-DNS path does not pin the origin with resolve().
        // Until network exposes a pinned-target proxy connector, refuse a
        // user-selected proxy explicitly; never silently route around it.
        if let FetchClient::Managed(store) = &self.client {
            let settings = store
                .proxy_settings_secret()
                .await
                .map_err(|error| failure(format!("cannot read proxy policy: {error}")))?;
            require_direct_proxy_policy(settings.mode.is_custom())?;
        }
        let port = url
            .port_or_known_default()
            .ok_or_else(|| failure("URL has no usable port"))?;
        let addresses = match url.host() {
            Some(Host::Ipv4(ip)) => vec![SocketAddr::new(ip.into(), port)],
            Some(Host::Ipv6(ip)) => vec![SocketAddr::new(ip.into(), port)],
            Some(Host::Domain(host)) => lookup_host((host, port))
                .await
                .map_err(|error| failure(format!("DNS lookup failed: {error}")))?
                .collect::<Vec<_>>(),
            None => return Err(failure("URL is missing a host")),
        };
        if addresses.is_empty() {
            return Err(failure("DNS lookup returned no addresses"));
        }
        // Every literal address and every DNS answer goes through the shared
        // public address policy. A domain answer in a reserved range is
        // rejected exactly like a literal IP or a redirect target: fake-IP
        // resolvers (Surge, Clash, etc.) that answer 198.18.0.0/15 cannot be
        // used with WebFetch.
        if addresses
            .iter()
            .any(|address| !is_public_address(address.ip()))
        {
            return Err(failure("URL resolves to a non-public address"));
        }
        let client = pinned_client(reqwest::Client::builder().use_native_tls(), url, &addresses)?;
        client
            .get(url.clone())
            .header(
                USER_AGENT,
                "Mozilla/5.0 (compatible; CursorBYOK/0.1; +https://github.com)",
            )
            .header(
                ACCEPT,
                "text/markdown, text/plain;q=0.9, text/html;q=0.8, application/xhtml+xml;q=0.8, application/json;q=0.7, */*;q=0.1",
            )
            .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    timeout_failure(format!("request failed: {error}"))
                } else {
                    failure(format!("request failed: {error}"))
                }
            })
    }
}

fn require_direct_proxy_policy(custom_proxy: bool) -> Result<(), FetchError> {
    if custom_proxy {
        return Err(failure("WebFetch cannot use the configured proxy safely: the network client has no pinned-target proxy transport. The request was not sent; it was not retried directly."));
    }
    Ok(())
}

fn pinned_client(
    builder: reqwest::ClientBuilder,
    url: &Url,
    addresses: &[SocketAddr],
) -> Result<reqwest::Client, FetchError> {
    // WebFetch is strictly direct, not the general outbound client. Disable
    // automatic OS/environment proxies too: otherwise origin DNS is delegated
    // to an unchecked proxy. This limitation is explicit, not proxy support.
    let mut builder = builder
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(10));
    if let Some(Host::Domain(host)) = url.host() {
        builder = builder.resolve_to_addrs(host, addresses);
    }
    builder
        .build()
        .map_err(|error| failure(format!("HTTP client failed: {error}")))
}

impl Default for WebFetch {
    fn default() -> Self {
        Self::built_in()
    }
}

async fn page(response: Response) -> Result<FetchedPage, FetchError> {
    let url = response.url().to_string();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    if response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|length| length > MAX_RESPONSE_SIZE)
    {
        return Err(failure("response exceeds 5 MiB"));
    }
    let body = limited_body(response).await?;
    let text = decode(&body, &content_type)?;
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let markdown = match media_type.as_str() {
        "text/html" | "application/xhtml+xml" => {
            let source_url = url.clone();
            tokio::task::spawn_blocking(move || readable_markdown(&text, &source_url))
                .await
                .map_err(|error| failure(format!("content task failed: {error}")))??
        }
        "text/markdown" | "text/x-markdown" | "text/plain" => text,
        "application/json" => format!("```json\n{text}\n```"),
        "application/xml" | "text/xml" => format!("```xml\n{text}\n```"),
        value if value.starts_with("text/") => text,
        _ => return Err(failure(format!("unsupported content type: {media_type}"))),
    };
    if markdown.trim().is_empty() {
        return Err(failure("response contains no readable content"));
    }
    Ok(FetchedPage {
        url,
        markdown,
        output_location: None,
    })
}

async fn limited_body(response: Response) -> Result<BytesMut, FetchError> {
    let mut body = BytesMut::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            if error.is_timeout() {
                timeout_failure(format!("response failed: {error}"))
            } else {
                failure(format!("response failed: {error}"))
            }
        })?;
        if body.len() + chunk.len() > MAX_RESPONSE_SIZE {
            return Err(failure("response exceeds 5 MiB"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn readable_markdown(html: &str, url: &str) -> Result<String, FetchError> {
    let mut readability = Readability::new(
        html,
        Some(url),
        Some(Config {
            max_elements_to_parse: 50_000,
            text_mode: TextMode::Markdown,
            ..Default::default()
        }),
    )
    .map_err(|error| failure(format!("HTML parse failed: {error}")))?;
    let article = readability
        .parse()
        .map_err(|error| failure(format!("article extraction failed: {error}")))?;
    let body = article.text_content.trim().to_string();
    let title = article.title.trim();
    let heading = format!("# {title}");
    Ok(if title.is_empty() || body.starts_with(&heading) {
        body
    } else {
        format!("# {title}\n\n{body}")
    })
}

fn decode(bytes: &[u8], content_type: &str) -> Result<String, FetchError> {
    let charset = content_type.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.trim().split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches(['\'', '"']))
    });
    let encoding = match charset {
        Some(label) => encoding_rs::Encoding::for_label(label.as_bytes())
            .ok_or_else(|| failure(format!("unsupported charset: {label}")))?,
        None => encoding_rs::UTF_8,
    };
    let (text, _, malformed) = encoding.decode(bytes);
    if malformed {
        return Err(failure("response contains malformed text"));
    }
    Ok(text.into_owned())
}

/// Conservative public-address policy for WebFetch. Transition ranges are
/// excluded because they can encode private IPv4 hosts.
fn is_public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let value = u32::from(ip);
    ![
        (0x0000_0000, 8),
        (0x0a00_0000, 8),
        (0x6440_0000, 10),
        (0x7f00_0000, 8),
        (0xa9fe_0000, 16),
        (0xac10_0000, 12),
        (0xc000_0000, 24),
        (0xc000_0200, 24),
        (0xc0a8_0000, 16),
        (0xc612_0000, 15),
        (0xc633_6400, 24),
        (0xcb00_7100, 24),
        (0xe000_0000, 3),
    ]
    .into_iter()
    .any(|(network, prefix)| value >> (32 - prefix) == network >> (32 - prefix))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let value = u128::from(ip);
    // Global unicast, excluding IETF protocol assignments, documentation and
    // 6to4. This also rejects mapped IPv4, NAT64, ULA, link-local and multicast.
    value >> 125 == 1
        && value >> 105 != u128::from("2001::".parse::<Ipv6Addr>().unwrap()) >> 105
        && value >> 112 != 0x2002
        && value >> 96 != 0x2001_0db8
        && value >> 108 != 0x3fff0
}

fn parse_url(value: &str) -> Result<Url, FetchError> {
    let url = Url::parse(value).map_err(|error| failure(format!("invalid URL: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(failure("URL must use http or https"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(failure("URL credentials are not allowed"));
    }
    if url.host_str().is_none() {
        return Err(failure("URL is missing a host"));
    }
    Ok(url)
}

fn failure(message: impl Into<String>) -> FetchError {
    FetchError {
        message: message.into(),
        timed_out: false,
    }
}

fn timeout_failure(message: impl Into<String>) -> FetchError {
    FetchError {
        message: message.into(),
        timed_out: true,
    }
}

#[cfg(test)]
#[path = "../tests/unit/search/fetch.rs"]
mod tests;
