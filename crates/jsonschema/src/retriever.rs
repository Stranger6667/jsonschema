//! Logic for retrieving external resources.
use referencing::{Retrieve, Uri};
use serde_json::Value;

#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
use std::time::{Duration, Instant};

#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
use crate::HttpOptions;

/// Error that can occur when creating an HTTP retriever.
#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
#[derive(Debug)]
pub enum HttpRetrieverError {
    /// Failed to read certificate file.
    CertificateRead {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    /// Failed to parse certificate.
    CertificateParse {
        path: std::path::PathBuf,
        source: reqwest::Error,
    },
    /// Failed to build HTTP client.
    ClientBuild(reqwest::Error),
}

#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
impl std::fmt::Display for HttpRetrieverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CertificateRead { path, source } => {
                write!(
                    f,
                    "Failed to read certificate file '{}': {source}",
                    path.display()
                )
            }
            Self::CertificateParse { path, source } => {
                write!(
                    f,
                    "Failed to parse certificate '{}': {source}",
                    path.display()
                )
            }
            Self::ClientBuild(e) => write!(f, "Failed to build HTTP client: {e}"),
        }
    }
}

#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
impl std::error::Error for HttpRetrieverError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CertificateRead { source, .. } => Some(source),
            Self::CertificateParse { source, .. } | Self::ClientBuild(source) => Some(source),
        }
    }
}

/// Load every certificate from a PEM file.
#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
fn load_certificates(
    path: &std::path::Path,
) -> Result<Vec<reqwest::Certificate>, HttpRetrieverError> {
    let cert_data = std::fs::read(path).map_err(|e| HttpRetrieverError::CertificateRead {
        path: path.to_path_buf(),
        source: e,
    })?;
    let certificates = reqwest::Certificate::from_pem_bundle(&cert_data).map_err(|e| {
        HttpRetrieverError::CertificateParse {
            path: path.to_path_buf(),
            source: e,
        }
    })?;
    if certificates.is_empty() {
        return Err(HttpRetrieverError::CertificateRead {
            path: path.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "no certificates found"),
        });
    }
    Ok(certificates)
}

/// Configure an HTTP client builder with the given options.
/// Works with both `reqwest::ClientBuilder` and `reqwest::blocking::ClientBuilder`.
#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
macro_rules! configure_http_client {
    ($builder:expr, $options:expr) => {{
        let mut builder = $builder;
        if let Some(connect_timeout) = $options.connect_timeout {
            builder = builder.connect_timeout(connect_timeout);
        }
        if $options.danger_accept_invalid_certs {
            builder = builder.danger_accept_invalid_certs(true);
        }
        if let Some(cert_path) = &$options.root_certificate {
            for certificate in load_certificates(cert_path)? {
                builder = builder.add_root_certificate(certificate);
            }
        }
        builder
    }};
}

#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
fn install_tls_provider() {
    // When both features are enabled (e.g. `--all-features`), keep aws-lc-rs
    // as the effective default provider.
    #[cfg(feature = "tls-aws-lc-rs")]
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    #[cfg(all(not(feature = "tls-aws-lc-rs"), feature = "tls-ring"))]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Build a GET request that ends once `timeout` has passed since `started`.
/// Works with both `reqwest::Client` and `reqwest::blocking::Client`.
///
/// The timeout is set on the request, as the blocking client applies its own one to the headers and
/// to the body separately.
#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
macro_rules! get_request {
    ($client:expr, $uri:expr, $timeout:expr, $started:expr) => {{
        let request = $client.get($uri.as_str());
        match $timeout {
            Some(timeout) => request.timeout(timeout.saturating_sub($started.elapsed())),
            None => request,
        }
    }};
}

/// Whether an open connection ended before the response, as when the server closes an idle one just
/// as the next request reuses it.
#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
fn is_connection_lost(error: &reqwest::Error) -> bool {
    error.is_request() && !error.is_connect() && !error.is_timeout()
}

pub(crate) struct OfflineRetriever;

impl Retrieve for OfflineRetriever {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("Retrieval is disabled, cannot fetch {uri}").into())
    }
}

#[cfg(feature = "resolve-async")]
#[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
impl referencing::AsyncRetrieve for OfflineRetriever {
    async fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("Retrieval is disabled, cannot fetch {uri}").into())
    }
}

pub(crate) struct DefaultRetriever;

/// HTTP-based schema retriever with configurable client options.
///
/// Fetches `http`/`https` URIs with a configured [`reqwest`](https://docs.rs/reqwest) client, and
/// `file` URIs with the `resolve-file` feature.
///
/// # Example
///
/// ```rust,no_run
/// use std::time::Duration;
/// use jsonschema::{HttpOptions, HttpRetriever};
///
/// let http_options = HttpOptions::new()
///     .timeout(Duration::from_secs(30));
///
/// let retriever = HttpRetriever::new(&http_options)
///     .expect("Failed to create HTTP retriever");
/// ```
#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
#[derive(Debug)]
pub struct HttpRetriever {
    client: reqwest::blocking::Client,
    timeout: Option<Duration>,
}

#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
impl HttpRetriever {
    /// Create a new HTTP retriever with the given options.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The certificate file cannot be read
    /// - The certificate is not valid PEM
    /// - The HTTP client cannot be built
    pub fn new(options: &HttpOptions) -> Result<Self, HttpRetrieverError> {
        install_tls_provider();

        let builder = configure_http_client!(reqwest::blocking::Client::builder(), options);
        Ok(Self {
            client: builder.build().map_err(HttpRetrieverError::ClientBuild)?,
            timeout: options.timeout,
        })
    }
}

#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
impl Retrieve for HttpRetriever {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        match uri.scheme().as_str() {
            "http" | "https" => {
                let started = Instant::now();
                let send = || get_request!(self.client, uri, self.timeout, started).send();
                let response = send().or_else(|error| {
                    if is_connection_lost(&error) {
                        send()
                    } else {
                        Err(error)
                    }
                })?;
                Ok(response.json()?)
            }
            "file" => {
                #[cfg(feature = "resolve-file")]
                {
                    let path = uri.path().as_str();
                    let path = {
                        #[cfg(windows)]
                        {
                            let path = path.trim_start_matches('/').replace('/', "\\");
                            std::path::PathBuf::from(path)
                        }
                        #[cfg(not(windows))]
                        {
                            std::path::PathBuf::from(path)
                        }
                    };
                    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
                }
                #[cfg(not(feature = "resolve-file"))]
                {
                    Err("`resolve-file` feature or a custom resolver is required to resolve external schemas via files".into())
                }
            }
            scheme => Err(format!("Unknown scheme {scheme}").into()),
        }
    }
}

/// Async HTTP-based schema retriever with configurable client options.
///
/// Fetches `http`/`https` URIs with a configured async [`reqwest`](https://docs.rs/reqwest)
/// client, and `file` URIs with the `resolve-file` feature.
#[cfg(all(
    feature = "resolve-http",
    feature = "resolve-async",
    not(target_arch = "wasm32")
))]
#[derive(Debug)]
pub struct AsyncHttpRetriever {
    client: reqwest::Client,
    timeout: Option<Duration>,
}

#[cfg(all(
    feature = "resolve-http",
    feature = "resolve-async",
    not(target_arch = "wasm32")
))]
impl AsyncHttpRetriever {
    /// Create a new async HTTP retriever with the given options.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The certificate file cannot be read
    /// - The certificate is not valid PEM
    /// - The HTTP client cannot be built
    pub fn new(options: &HttpOptions) -> Result<Self, HttpRetrieverError> {
        install_tls_provider();

        let builder = configure_http_client!(reqwest::Client::builder(), options);
        Ok(Self {
            client: builder.build().map_err(HttpRetrieverError::ClientBuild)?,
            timeout: options.timeout,
        })
    }
}

#[cfg(all(
    feature = "resolve-http",
    feature = "resolve-async",
    not(target_arch = "wasm32")
))]
#[async_trait::async_trait]
impl referencing::AsyncRetrieve for AsyncHttpRetriever {
    async fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        match uri.scheme().as_str() {
            "http" | "https" => {
                let started = Instant::now();
                let send = || get_request!(self.client, uri, self.timeout, started).send();
                let response = match send().await {
                    Err(error) if is_connection_lost(&error) => send().await?,
                    result => result?,
                };
                Ok(response.json().await?)
            }
            "file" => {
                #[cfg(feature = "resolve-file")]
                {
                    let path = uri.path().as_str().to_string();
                    let contents = tokio::task::spawn_blocking(
                        move || -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
                            let path = {
                                #[cfg(windows)]
                                {
                                    let path = path.trim_start_matches('/').replace('/', "\\");
                                    std::path::PathBuf::from(path)
                                }
                                #[cfg(not(windows))]
                                {
                                    std::path::PathBuf::from(path)
                                }
                            };
                            Ok(serde_json::from_slice(&std::fs::read(path)?)?)
                        },
                    )
                    .await??;
                    Ok(contents)
                }
                #[cfg(not(feature = "resolve-file"))]
                {
                    Err("`resolve-file` feature or a custom resolver is required to resolve external schemas via files".into())
                }
            }
            scheme => Err(format!("Unknown scheme {scheme}").into()),
        }
    }
}

impl Retrieve for DefaultRetriever {
    #[allow(unused)]
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Err("External references are not supported on wasm32-unknown-unknown".into())
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        match uri.scheme().as_str() {
            "http" | "https" => {
                #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
                {
                    install_tls_provider();

                    Ok(reqwest::blocking::get(uri.as_str())?.json()?)
                }
                #[cfg(all(feature = "resolve-http", target_arch = "wasm32"))]
                {
                    Err("Synchronous HTTP retrieval is not supported on wasm32 targets. Use async_validator_for with the resolve-async feature instead".into())
                }
                #[cfg(not(feature = "resolve-http"))]
                {
                    Err("`resolve-http` feature or a custom resolver is required to resolve external schemas via HTTP".into())
                }
            }
            "file" => {
                #[cfg(feature = "resolve-file")]
                {
                    let path = uri.path().as_str();
                    let path = {
                        #[cfg(windows)]
                        {
                            let path = path.trim_start_matches('/').replace('/', "\\");
                            std::path::PathBuf::from(path)
                        }
                        #[cfg(not(windows))]
                        {
                            std::path::PathBuf::from(path)
                        }
                    };
                    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
                }
                #[cfg(not(feature = "resolve-file"))]
                {
                    Err("`resolve-file` feature or a custom resolver is required to resolve external schemas via files".into())
                }
            }
            scheme => Err(format!("Unknown scheme {scheme}").into()),
        }
    }
}

#[cfg(feature = "resolve-async")]
#[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
impl referencing::AsyncRetrieve for DefaultRetriever {
    #[allow(unused)]
    async fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Err("External references are not supported on wasm32-unknown-unknown".into())
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        match uri.scheme().as_str() {
            "http" | "https" => {
                #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
                {
                    install_tls_provider();

                    Ok(reqwest::get(uri.as_str()).await?.json().await?)
                }
                #[cfg(all(
                    feature = "resolve-http",
                    target_arch = "wasm32",
                    any(target_os = "unknown", target_os = "none"),
                ))]
                {
                    Ok(reqwest::get(uri.as_str()).await?.json().await?)
                }
                #[cfg(all(
                    feature = "resolve-http",
                    target_arch = "wasm32",
                    not(any(target_os = "unknown", target_os = "none")),
                ))]
                {
                    Err("HTTP retrieval is not supported on this wasm32 target; provide a custom `AsyncRetrieve` to resolve external schemas via HTTP".into())
                }
                #[cfg(not(feature = "resolve-http"))]
                Err("`resolve-http` feature or a custom resolver is required to resolve external schemas via HTTP".into())
            }
            "file" => {
                #[cfg(feature = "resolve-file")]
                {
                    // File operations are blocking, so we use tokio's spawn_blocking
                    let path = uri.path().as_str().to_string();
                    let contents = tokio::task::spawn_blocking(
                        move || -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
                            let path = {
                                #[cfg(windows)]
                                {
                                    let path = path.trim_start_matches('/').replace('/', "\\");
                                    std::path::PathBuf::from(path)
                                }
                                #[cfg(not(windows))]
                                {
                                    std::path::PathBuf::from(path)
                                }
                            };
                            Ok(serde_json::from_slice(&std::fs::read(path)?)?)
                        },
                    )
                    .await??;
                    Ok(contents)
                }
                #[cfg(not(feature = "resolve-file"))]
                {
                    Err("`resolve-file` feature or a custom resolver is required to resolve external schemas via files".into())
                }
            }
            scheme => Err(format!("Unknown scheme {scheme}").into()),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32"), feature = "resolve-file"))]
use percent_encoding::{AsciiSet, CONTROLS};

#[cfg(all(test, not(target_arch = "wasm32"), feature = "resolve-file"))]
const URI_SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'`')
    .add(b'#')
    .add(b'?')
    .add(b'{')
    .add(b'}')
    .add(b'/')
    .add(b'%');

#[cfg(all(
    test,
    not(target_arch = "wasm32"),
    not(target_os = "windows"),
    feature = "resolve-file"
))]
const UNIX_URI_SEGMENT: &AsciiSet = &URI_SEGMENT.add(b'\\');

#[cfg(all(test, not(target_arch = "wasm32"), feature = "resolve-file"))]
pub(crate) fn path_to_uri(path: &std::path::Path) -> String {
    use percent_encoding::percent_encode;

    let mut result = "file://".to_owned();

    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::ffi::OsStrExt;

        for component in path.components().skip(1) {
            result.push('/');
            result.extend(percent_encode(
                component.as_os_str().as_bytes(),
                UNIX_URI_SEGMENT,
            ));
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::path::{Component, Prefix};
        let mut components = path.components();

        match components.next() {
            Some(Component::Prefix(ref p)) => match p.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    result.push('/');
                    result.push(letter as char);
                    result.push(':');
                }
                _ => panic!("Unexpected path"),
            },
            _ => panic!("Unexpected path"),
        }

        for component in components {
            if component == Component::RootDir {
                continue;
            }

            let component = component.as_os_str().to_str().expect("Unexpected path");

            result.push('/');
            result.extend(percent_encode(component.as_bytes(), URI_SEGMENT));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    use super::path_to_uri;
    #[cfg(all(
        feature = "resolve-http",
        feature = "resolve-async",
        not(target_arch = "wasm32")
    ))]
    use crate::AsyncHttpRetriever;
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    use crate::{HttpOptions, HttpRetriever, HttpRetrieverError};
    use serde_json::json;
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(feature = "resolve-file", feature = "resolve-http")
    ))]
    use std::io::Write;
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    use std::{
        io::{BufRead, BufReader},
        net::{TcpListener, TcpStream},
        time::Duration,
    };
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    use test_case::test_case;

    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn read_request(reader: &mut BufReader<TcpStream>) {
        let mut line = String::new();
        // The request ends with an empty line; the retriever sends no body.
        while reader.read_line(&mut line).expect("reads the request") > 2 {
            line.clear();
        }
    }

    /// Serve `body` as JSON to one request on a local port and return the URL it listens on.
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn serve_once(body: &serde_json::Value) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds a local port");
        let address = listener.local_addr().expect("has an address");
        let body = body.to_string();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accepts a connection");
            let mut reader = BufReader::new(stream);
            read_request(&mut reader);
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("writes the response");
        });
        format!("http://{address}/schema.json")
    }

    /// Answer the first request on a local port, and close its connection on the second one without
    /// an answer. Every later connection gets one answer.
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn serve_closing_reused_connection() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds a local port");
        let address = listener.local_addr().expect("has an address");
        std::thread::spawn(move || {
            for (index, stream) in listener.incoming().enumerate() {
                let mut reader = BufReader::new(stream.expect("accepts a connection"));
                read_request(&mut reader);
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\n{{\"type\":\"integer\"}}"
                )
                .expect("writes the response");
                if index == 0 {
                    read_request(&mut reader);
                }
            }
        });
        format!("http://{address}/schema.json")
    }

    #[test_case(&HttpOptions::new(); "default options")]
    #[test_case(&HttpOptions::new().timeout(Duration::from_secs(30)); "timeout")]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_reused_connection_closed_by_server(options: &HttpOptions) {
        let uri =
            referencing::uri::from_str(&serve_closing_reused_connection()).expect("valid URI");
        let retriever = HttpRetriever::new(options).expect("builds the client");

        for _ in 0..2 {
            let schema =
                referencing::Retrieve::retrieve(&retriever, &uri).expect("retrieves the schema");
            assert_eq!(schema, json!({"type": "integer"}));
        }
    }

    #[test_case(&HttpOptions::new(); "default options")]
    #[test_case(&HttpOptions::new().timeout(Duration::from_secs(30)); "timeout")]
    #[tokio::test]
    #[cfg(all(
        feature = "resolve-http",
        feature = "resolve-async",
        not(target_arch = "wasm32")
    ))]
    async fn test_async_http_retriever_reused_connection_closed_by_server(options: &HttpOptions) {
        let uri =
            referencing::uri::from_str(&serve_closing_reused_connection()).expect("valid URI");
        let retriever = AsyncHttpRetriever::new(options).expect("builds the client");

        for _ in 0..2 {
            let schema = referencing::AsyncRetrieve::retrieve(&retriever, &uri)
                .await
                .expect("retrieves the schema");
            assert_eq!(schema, json!({"type": "integer"}));
        }
    }

    /// Wait before the headers of every response and again before its body.
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn serve_slow_headers_and_body(delay: Duration) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds a local port");
        let address = listener.local_addr().expect("has an address");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut reader = BufReader::new(stream.expect("accepts a connection"));
                read_request(&mut reader);
                std::thread::sleep(delay);
                // The client may be gone after its timeout
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\n"
                );
                std::thread::sleep(delay);
                let _ = write!(reader.get_mut(), "{{\"type\":\"integer\"}}");
            }
        });
        format!("http://{address}/schema.json")
    }

    /// Answer the first request at once. Wait before closing its connection on the second one, and
    /// again before answering on a new connection.
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn serve_slow_retry(delay: Duration) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds a local port");
        let address = listener.local_addr().expect("has an address");
        std::thread::spawn(move || {
            for (index, stream) in listener.incoming().enumerate() {
                let mut reader = BufReader::new(stream.expect("accepts a connection"));
                read_request(&mut reader);
                if index > 0 {
                    std::thread::sleep(delay);
                }
                // The client may be gone after its timeout
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\n{{\"type\":\"integer\"}}"
                );
                if index == 0 {
                    read_request(&mut reader);
                    std::thread::sleep(delay);
                }
            }
        });
        format!("http://{address}/schema.json")
    }

    // Each delay is within the timeout, both together are not.
    #[test_case(serve_slow_headers_and_body, 0; "headers and body")]
    #[test_case(serve_slow_retry, 1; "request sent again")]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_timeout_covers_whole_request(
        serve: fn(Duration) -> String,
        retrieved_before: usize,
    ) {
        let uri =
            referencing::uri::from_str(&serve(Duration::from_millis(1200))).expect("valid URI");
        let options = HttpOptions::new().timeout(Duration::from_secs(2));
        let retriever = HttpRetriever::new(&options).expect("builds the client");
        for _ in 0..retrieved_before {
            referencing::Retrieve::retrieve(&retriever, &uri).expect("retrieves the schema");
        }

        let error = referencing::Retrieve::retrieve(&retriever, &uri).expect_err("times out");

        assert!(error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_timeout));
    }

    #[test_case(serve_slow_headers_and_body, 0; "headers and body")]
    #[test_case(serve_slow_retry, 1; "request sent again")]
    #[tokio::test]
    #[cfg(all(
        feature = "resolve-http",
        feature = "resolve-async",
        not(target_arch = "wasm32")
    ))]
    async fn test_async_http_retriever_timeout_covers_whole_request(
        serve: fn(Duration) -> String,
        retrieved_before: usize,
    ) {
        let uri =
            referencing::uri::from_str(&serve(Duration::from_millis(1200))).expect("valid URI");
        let options = HttpOptions::new().timeout(Duration::from_secs(2));
        let retriever = AsyncHttpRetriever::new(&options).expect("builds the client");
        for _ in 0..retrieved_before {
            referencing::AsyncRetrieve::retrieve(&retriever, &uri)
                .await
                .expect("retrieves the schema");
        }

        let error = referencing::AsyncRetrieve::retrieve(&retriever, &uri)
            .await
            .expect_err("times out");

        assert!(error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_timeout));
    }

    #[test]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_retrieve_from_file() {
        let mut temp_file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let external_schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "required": ["name"]
        });
        write!(temp_file, "{external_schema}").expect("Failed to write to temp file");

        let uri = path_to_uri(temp_file.path());

        let schema = json!({
            "type": "object",
            "properties": {
                "user": { "$ref": uri }
            }
        });

        let validator = crate::validator_for(&schema).expect("Schema compilation failed");

        let valid = json!({"user": {"name": "John Doe"}});
        assert!(validator.is_valid(&valid));

        let invalid = json!({"user": {}});
        assert!(!validator.is_valid(&invalid));
    }

    #[test]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_retrieve_file_contents() {
        use referencing::Retrieve;

        let retrieve = |content: &str| {
            let dir = tempfile::tempdir().expect("Failed to create temp dir");
            let path = dir.path().join("schema.json");
            std::fs::write(&path, content).expect("Failed to write schema");
            let uri = referencing::uri::from_str(&path_to_uri(&path)).expect("Invalid URI");
            super::DefaultRetriever
                .retrieve(&uri)
                .map_err(|error| error.to_string())
        };

        // Larger than any read buffer, with multi-byte characters throughout
        let properties: serde_json::Map<_, _> = (0..2000)
            .map(|i| {
                (
                    format!("prop_{i}_\u{e9}\u{65e5}\u{1f389}"),
                    json!({"type": "string", "description": format!("{i} \u{4e2d}\u{1f600}")}),
                )
            })
            .collect();
        let large = json!({"type": "object", "properties": properties});
        assert_eq!(retrieve(&format!("{large:#}\n")), Ok(large));

        // Parse errors keep their position
        let error = retrieve("{\n  \"type\": \"string\",\n}").expect_err("Should fail");
        assert!(error.contains("line 3 column 1"), "{error}");
        let error = retrieve("{\"type\": \"string\"} []").expect_err("Should fail");
        assert!(error.contains("trailing characters"), "{error}");
        assert!(retrieve("").is_err());
    }

    #[test]
    fn test_unknown_scheme() {
        let schema = json!({
            "type": "object",
            "properties": {
                "test": { "$ref": "unknown-schema://test" }
            }
        });

        let result = crate::validator_for(&schema);

        assert!(result.is_err());
        let error = result.unwrap_err().to_string();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        assert!(error.contains("Unknown scheme"));
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        assert!(error.contains("External references are not supported on wasm32-unknown-unknown"));
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn create_temp_file(dir: &tempfile::TempDir, name: &str, content: &str) -> String {
        let file_path = dir.path().join(name);
        std::fs::write(&file_path, content).unwrap();
        file_path.to_str().unwrap().to_string()
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_with_default_options() {
        let options = HttpOptions::new();
        let retriever = HttpRetriever::new(&options);
        assert!(retriever.is_ok());
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_nonexistent_cert() {
        let options = HttpOptions::new().add_root_certificate("/nonexistent/cert.pem");
        let result = HttpRetriever::new(&options);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, HttpRetrieverError::CertificateRead { .. }));
        assert!(err.to_string().contains("/nonexistent/cert.pem"));
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_error_source() {
        use std::error::Error;

        let options = HttpOptions::new().add_root_certificate("/nonexistent/cert.pem");
        let err = HttpRetriever::new(&options).unwrap_err();
        assert!(err.source().is_some());
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_with_valid_certificate() {
        // Test certificate file generated with:
        // openssl req -x509 -newkey rsa:2048 -keyout /dev/null -out cert.pem -days 3650 -nodes -subj "/CN=test"
        let cert_path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/test_cert.pem");
        let options = HttpOptions::new().add_root_certificate(&cert_path);
        let retriever = HttpRetriever::new(&options);
        assert!(retriever.is_ok(), "Failed: {:?}", retriever.err());
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_with_http_options_default() {
        let http_options = HttpOptions::new();
        let schema = json!({"type": "string"});
        let result = crate::options().with_http_options(&http_options);
        assert!(result.is_ok());
        let validator = result.unwrap().build(&schema);
        assert!(validator.is_ok());
        assert!(validator.unwrap().is_valid(&json!("test")));
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_with_http_options_with_timeouts() {
        use std::time::Duration;

        let http_options = HttpOptions::new()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30));
        let schema = json!({"type": "integer"});
        let result = crate::options().with_http_options(&http_options);
        assert!(result.is_ok());
        let validator = result.unwrap().build(&schema).unwrap();
        assert!(validator.is_valid(&json!(42)));
        assert!(!validator.is_valid(&json!("not an integer")));
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_with_http_options_invalid_cert() {
        let http_options = HttpOptions::new().add_root_certificate("/nonexistent/cert.pem");
        let result = crate::options().with_http_options(&http_options);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("/nonexistent/cert.pem"));
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_with_http_options_danger_accept_invalid_certs() {
        let http_options = HttpOptions::new().danger_accept_invalid_certs(true);
        let schema = json!({"type": "boolean"});
        let result = crate::options().with_http_options(&http_options);
        assert!(result.is_ok());
        let validator = result.unwrap().build(&schema).unwrap();
        assert!(validator.is_valid(&json!(true)));
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_retrieve_trait() {
        use referencing::Retrieve;
        use std::time::Duration;

        let schema = json!({"$id": "https://example.com/schema.json", "type": "string"});
        let options = HttpOptions::new().timeout(Duration::from_secs(30));
        let retriever = HttpRetriever::new(&options).unwrap();
        let uri = referencing::uri::from_str(&serve_once(&schema)).unwrap();
        assert_eq!(retriever.retrieve(&uri).expect("retrieves"), schema);
    }

    #[test]
    #[cfg(all(
        feature = "resolve-http",
        feature = "resolve-file",
        not(target_arch = "wasm32")
    ))]
    fn test_http_retriever_file_scheme() {
        use referencing::Retrieve;

        let dir = tempfile::tempdir().unwrap();
        let schema_content = r#"{"type": "string"}"#;
        let schema_path = dir.path().join("schema.json");
        std::fs::write(&schema_path, schema_content).unwrap();

        let options = HttpOptions::new();
        let retriever = HttpRetriever::new(&options).unwrap();
        let uri = referencing::uri::from_str(&path_to_uri(&schema_path)).unwrap();
        let result = retriever.retrieve(&uri);
        assert!(result.is_ok());
        let schema = result.unwrap();
        assert_eq!(schema, json!({"type": "string"}));
    }

    #[test]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_unknown_scheme() {
        use referencing::Retrieve;

        let options = HttpOptions::new();
        let retriever = HttpRetriever::new(&options).unwrap();
        let uri = referencing::uri::from_str("ftp://example.com/schema.json").unwrap();
        let result = retriever.retrieve(&uri);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Unknown scheme"));
    }

    #[test_case(b"", "Failed to read certificate file '{path}': no certificates found"; "empty file")]
    #[test_case(b"not a certificate\n", "Failed to read certificate file '{path}': no certificates found"; "no PEM section")]
    #[test_case(
        b"-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
        "Failed to read certificate file '{path}': no certificates found";
        "only a private key"
    )]
    #[test_case(
        b"-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n",
        "Failed to parse certificate '{path}': builder error";
        "invalid base64"
    )]
    #[test_case(
        b"-----BEGIN CERTIFICATE-----\nAAAA\n",
        "Failed to parse certificate '{path}': builder error";
        "unterminated section"
    )]
    #[test_case(
        b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        "Failed to build HTTP client: builder error";
        "not a DER certificate"
    )]
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    fn test_http_retriever_unusable_certificate_file(content: &[u8], expected: &str) {
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), content).unwrap();

        let options = HttpOptions::new().add_root_certificate(temp.path());
        let error = HttpRetriever::new(&options).unwrap_err();
        assert_eq!(
            error.to_string(),
            expected.replace("{path}", &temp.path().display().to_string())
        );
        // The message ends with the underlying error, which is also the source
        let source = std::error::Error::source(&error).expect("Has a source");
        assert!(error.to_string().ends_with(&format!(": {source}")));
    }

    #[tokio::test]
    #[cfg(all(
        feature = "resolve-http",
        feature = "resolve-async",
        not(target_arch = "wasm32")
    ))]
    async fn test_async_http_retriever_retrieve_trait() {
        use referencing::AsyncRetrieve;
        use serde_json::Value;
        use std::time::Duration;

        let schema = json!({"$id": "https://example.com/schema.json", "type": "string"});
        let options = HttpOptions::new().timeout(Duration::from_secs(30));
        let retriever = AsyncHttpRetriever::new(&options).unwrap();
        let uri = referencing::uri::from_str(&serve_once(&schema)).unwrap();
        let retrieved: Value = retriever.retrieve(&uri).await.expect("retrieves");
        assert_eq!(retrieved, schema);
    }

    #[tokio::test]
    #[cfg(all(
        feature = "resolve-http",
        feature = "resolve-async",
        feature = "resolve-file",
        not(target_arch = "wasm32")
    ))]
    async fn test_async_http_retriever_file_scheme() {
        use referencing::AsyncRetrieve;
        use serde_json::Value;

        let dir = tempfile::tempdir().unwrap();
        let schema_content = r#"{"type": "integer"}"#;
        let schema_path = dir.path().join("schema.json");
        std::fs::write(&schema_path, schema_content).unwrap();

        let options = HttpOptions::new();
        let retriever = AsyncHttpRetriever::new(&options).unwrap();
        let uri = referencing::uri::from_str(&path_to_uri(&schema_path)).unwrap();
        let result: Result<Value, _> = retriever.retrieve(&uri).await;
        assert!(result.is_ok());
        let schema = result.unwrap();
        assert_eq!(schema, json!({"type": "integer"}));
    }

    #[tokio::test]
    #[cfg(all(
        feature = "resolve-http",
        feature = "resolve-async",
        not(target_arch = "wasm32")
    ))]
    async fn test_async_http_retriever_unknown_scheme() {
        use referencing::AsyncRetrieve;
        use serde_json::Value;

        let options = HttpOptions::new();
        let retriever = AsyncHttpRetriever::new(&options).unwrap();
        let uri = referencing::uri::from_str("ftp://example.com/schema.json").unwrap();
        let result: Result<Value, _> = retriever.retrieve(&uri).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Unknown scheme"));
    }

    #[test]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_with_base_uri_resolution() {
        let dir = tempfile::tempdir().unwrap();

        let b_schema = r#"
        {
            "type": "object",
            "properties": {
                "age": { "type": "number" }
            },
            "required": ["age"]
        }
        "#;
        let _b_path = create_temp_file(&dir, "b.json", b_schema);

        let a_schema = r#"
        {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "./b.json",
            "type": "object"
        }
        "#;
        let a_path = create_temp_file(&dir, "a.json", a_schema);

        let valid_instance = serde_json::json!({ "age": 30 });

        let schema_str = std::fs::read_to_string(&a_path).unwrap();
        let schema_json: serde_json::Value = serde_json::from_str(&schema_str).unwrap();

        let base_uri = path_to_uri(dir.path());
        let validator = crate::options()
            .with_base_uri(format!("{base_uri}/"))
            .build(&schema_json)
            .expect("Schema compilation failed");

        assert!(validator.is_valid(&valid_instance));

        let invalid_instance = serde_json::json!({ "age": "thirty" });
        assert!(!validator.is_valid(&invalid_instance));
    }
}

#[cfg(all(test, feature = "resolve-async", not(target_arch = "wasm32")))]
mod async_tests {
    use super::*;
    use crate::Registry;
    use serde_json::json;
    #[cfg(feature = "resolve-file")]
    use std::io::Write;

    #[tokio::test]
    #[cfg(feature = "resolve-file")]
    async fn test_async_retrieve_from_file() {
        let mut temp_file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let external_schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "required": ["name"]
        });
        write!(temp_file, "{external_schema}").expect("Failed to write to temp file");

        let uri = path_to_uri(temp_file.path());

        let schema = json!({
            "type": "object",
            "properties": {
                "user": { "$ref": uri }
            }
        });

        let validator = crate::async_options()
            .with_base_uri("http://example.com/schema")
            .with_retriever(DefaultRetriever)
            .build(&schema)
            .await
            .expect("Invalid schema");

        let valid = json!({"user": {"name": "John Doe"}});
        assert!(validator.is_valid(&valid));

        let invalid = json!({"user": {}});
        assert!(!validator.is_valid(&invalid));
    }

    #[tokio::test]
    async fn test_async_unknown_scheme() {
        let schema = json!({
            "type": "object",
            "properties": {
                "test": { "$ref": "unknown-schema://test" }
            }
        });

        let result = Registry::new()
            .async_retriever(DefaultRetriever)
            .add("http://example.com/schema", schema)
            .expect("Resource should be accepted")
            .async_prepare()
            .await;

        assert!(result.is_err());
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Unknown scheme"));
    }

    #[tokio::test]
    #[cfg(feature = "resolve-file")]
    async fn test_async_concurrent_retrievals() {
        let mut temp_files = vec![];
        let mut uris = vec![];

        for i in 0..3 {
            let mut temp_file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
            let schema = json!({
                "type": "object",
                "properties": {
                    "field": { "type": "string", "minLength": i }
                }
            });
            write!(temp_file, "{schema}").expect("Failed to write to temp file");
            uris.push(path_to_uri(temp_file.path()));
            temp_files.push(temp_file);
        }

        let schema = json!({
            "type": "object",
            "properties": {
                "obj1": { "$ref": uris[0] },
                "obj2": { "$ref": uris[1] },
                "obj3": { "$ref": uris[2] }
            }
        });

        let validator = crate::async_options()
            .with_base_uri("http://example.com/schema")
            .with_retriever(DefaultRetriever)
            .build(&schema)
            .await
            .expect("Invalid schema");

        let valid = json!({
            "obj1": { "field": "" },      // minLength: 0
            "obj2": { "field": "a" },     // minLength: 1
            "obj3": { "field": "ab" }     // minLength: 2
        });
        assert!(validator.is_valid(&valid));

        let invalid = json!({
            "obj1": { "field": "" },
            "obj2": { "field": "" },      // should be at least 1 char
            "obj3": { "field": "a" }      // should be at least 2 chars
        });
        assert!(!validator.is_valid(&invalid));
    }
}
