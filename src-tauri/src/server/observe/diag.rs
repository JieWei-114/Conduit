use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{routing::post, Json, Router};
use hickory_resolver::config::{ResolverConfig, GOOGLE};
use hickory_resolver::lookup::Lookup;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::{DnsError, NetError, NoRecords};
use hickory_resolver::proto::op::ResponseCode;
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::TokioResolver;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::server::attempt::{self, Attempt, Reply};

const TCP_TIMEOUT_MS: u64 = 5000;
const TLS_TIMEOUT_MS: u64 = 8000;
const PING_TIMEOUT_MS: u64 = 8000;
/// How long each DNS record lookup may take: they run at once, so this is the whole check's too.
const DNS_TIMEOUT_MS: u64 = 6000;

pub fn routes() -> Router {
    Router::new()
        .route("/tcp", post(tcp))
        .route("/tls", post(tls))
        .route("/dns", post(dns))
        .route("/ping", post(ping))
}

#[derive(Deserialize)]
struct TcpReq {
    host: Option<String>,
    port: Option<u16>,
}

async fn tcp(Json(req): Json<TcpReq>) -> Json<Value> {
    let (host, given) = split_target(&req.host.unwrap_or_default());
    let host = host.as_str();
    let port = req.port.filter(|p| *p != 0).or(given).unwrap_or(0);
    if host.is_empty() || port == 0 {
        return Json(json!({ "ok": false, "error": "host and port required" }));
    }
    let addr = host_port(host, port);
    let t0 = Instant::now();
    let att = Attempt::start(
        "TCP",
        &format!("tcp://{addr}"),
        HashMap::new(),
        Value::Null,
        0,
    );
    match timeout(
        Duration::from_millis(TCP_TIMEOUT_MS),
        TcpStream::connect(&addr),
    )
    .await
    {
        // which address answered: a name with several A and AAAA records may reach any of them
        Ok(Ok(stream)) => Json(json!({
            "ok": true,
            "open": true,
            "ms": t0.elapsed().as_millis(),
            "peer": stream.peer_addr().ok().map(|a| a.to_string()),
        })),
        Ok(Err(e)) => {
            let (detail, log) = att.failed("connect", &e, false, TCP_TIMEOUT_MS).await;
            Json(
                json!({ "ok": true, "open": false, "ms": att.elapsed_ms(), "error": attempt::describe(&e), "detail": detail, "log": log }),
            )
        }
        Err(_) => {
            let ms = t0.elapsed().as_millis();
            let (detail, log) = att
                .failed_with(
                    "timeout",
                    vec![format!("no TCP connection within {TCP_TIMEOUT_MS} ms")],
                    true,
                    TCP_TIMEOUT_MS,
                )
                .await;
            Json(
                json!({ "ok": true, "open": false, "ms": ms, "error": "timeout", "detail": detail, "log": log }),
            )
        }
    }
}

/// What a host field holds as the host alone, and the port it names: a pasted URL
/// (`https://api.x.com/health` → `api.x.com`, 443), `host:443`, `[::1]:8443`, `user@host`. A bare
/// IPv6 address (`::1`) is a host, not a host and a port.
pub fn split_target(input: &str) -> (String, Option<u16>) {
    let (host, port) = split_raw(input);
    (ascii_host(&host), port)
}

/// A host name as DNS, TCP and TLS take it: an internationalised one (`例子.测试`) in its ASCII
/// form (`xn--fsqu00a.xn--0zwm56d`), as browsers send it; an address or a name already in ASCII
/// as it is. One that is not a valid name stays as typed, for the check to say why it fails.
fn ascii_host(host: &str) -> String {
    if host.is_ascii() {
        return host.to_string();
    }
    match url::Host::parse(host) {
        Ok(url::Host::Domain(d)) => d,
        _ => host.to_string(),
    }
}

fn split_raw(input: &str) -> (String, Option<u16>) {
    let mut s = input.trim();
    let mut port = None;
    if let Some((scheme, rest)) = s.split_once("://") {
        port = match scheme.to_ascii_lowercase().as_str() {
            "https" | "wss" => Some(443),
            "http" | "ws" => Some(80),
            _ => None,
        };
        s = rest;
    }
    s = s.split(['/', '?', '#']).next().unwrap_or("");
    if let Some((_, host)) = s.rsplit_once('@') {
        s = host;
    }
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((host, after)) = rest.split_once(']') {
            let named = after.strip_prefix(':').and_then(|p| p.parse().ok());
            return (host.to_string(), named.or(port));
        }
    }
    match s.split_once(':') {
        Some((host, p)) if !p.contains(':') => match p.parse::<u16>() {
            Ok(n) => (host.to_string(), Some(n)),
            Err(_) => (s.to_string(), port),
        },
        _ => (s.to_string(), port),
    }
}

/// `host:port`, with an IPv6 literal in brackets.
fn host_port(host: &str, port: u16) -> String {
    let h = host.trim_matches(['[', ']']);
    if h.contains(':') {
        format!("[{h}]:{port}")
    } else {
        format!("{h}:{port}")
    }
}

#[derive(Deserialize)]
struct TlsReq {
    host: Option<String>,
    port: Option<u16>,
}

async fn tls(Json(req): Json<TlsReq>) -> Json<Value> {
    let (host, given) = split_target(&req.host.unwrap_or_default());
    if host.is_empty() {
        return Json(json!({ "ok": false, "error": "host required" }));
    }
    let port = req.port.filter(|p| *p != 0).or(given).unwrap_or(443);
    let t0 = Instant::now();
    let target = format!("https://{}", host_port(&host, port));
    let att = Attempt::start("TLS", &target, HashMap::new(), Value::Null, 0);
    match timeout(
        Duration::from_millis(TLS_TIMEOUT_MS),
        tls_probe(host.clone(), port),
    )
    .await
    {
        Ok(Ok(mut v)) => {
            v["ms"] = json!(t0.elapsed().as_millis());
            Json(v)
        }
        Ok(Err((stage, chain))) => {
            let message = chain.join(": ");
            let (detail, log) = att.failed_with(stage, chain, false, TLS_TIMEOUT_MS).await;
            Json(
                json!({ "ok": false, "stage": stage, "error": message, "detail": detail, "log": log, "ms": att.elapsed_ms() }),
            )
        }
        Err(_) => {
            let (detail, log) = att
                .failed_with(
                    "timeout",
                    vec![format!("no TLS handshake within {TLS_TIMEOUT_MS} ms")],
                    true,
                    TLS_TIMEOUT_MS,
                )
                .await;
            Json(
                json!({ "ok": false, "stage": "timeout", "error": "timeout", "detail": detail, "log": log, "ms": att.elapsed_ms() }),
            )
        }
    }
}

/// The certificate `host` serves, read as the TLS check does.
pub async fn certificate(host: &str, port: u16) -> Value {
    tls(Json(TlsReq { host: Some(host.into()), port: Some(port) })).await.0
}

/// Where a TLS check stopped, and the cause chain.
type TlsFailure = (&'static str, Vec<String>);

async fn tls_probe(host: String, port: u16) -> Result<Value, TlsFailure> {
    use tokio_rustls::rustls::pki_types::ServerName;
    use tokio_rustls::rustls::{ClientConfig, RootCertStore};
    use tokio_rustls::TlsConnector;

    let t0 = Instant::now();
    let stream = TcpStream::connect(host_port(&host, port))
        .await
        .map_err(|e| ("connect", attempt::chain(&e)))?;
    let tcp_ms = t0.elapsed().as_millis();

    // Accept any cert so it can always be inspected; trust is judged separately below.
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut config = ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAll))
        .with_no_client_auth();
    // offered as a browser would, so the answer says whether the server speaks HTTP/2
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    let bare = host.trim_matches(['[', ']']).to_string();
    let server_name =
        ServerName::try_from(bare.clone()).map_err(|e| ("request", attempt::chain(&e)))?;
    let connector = TlsConnector::from(Arc::new(config));
    let t1 = Instant::now();
    let conn = connector
        .connect(server_name, stream)
        .await
        .map_err(|e| ("handshake", attempt::chain(&e)))?;
    let handshake_ms = t1.elapsed().as_millis();

    let (_, tls_state) = conn.get_ref();
    let protocol = tls_state
        .protocol_version()
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let alpn = tls_state
        .alpn_protocol()
        .map(|p| String::from_utf8_lossy(p).into_owned());
    let cipher = tls_state
        .negotiated_cipher_suite()
        .map(|c| format!("{:?}", c.suite()));
    let certs: Vec<_> = tls_state
        .peer_certificates()
        .ok_or_else(|| ("handshake", vec!["no peer certificate".to_string()]))?
        .iter()
        .map(|c| c.clone().into_owned())
        .collect();
    let leaf = certs
        .first()
        .ok_or_else(|| ("handshake", vec!["empty certificate chain".to_string()]))?;

    // what public clients trust: the Mozilla root list bundled in conduit (webpki-roots)
    let (authorized, auth_error) = verify_chain(&roots, &certs, &bare);
    // what this Mac trusts: its keychains, an internal or corporate CA the user added included
    let (os_trusted, os_error) = verify_with_os(certs.clone(), bare.clone()).await;

    let mut v =
        parse_cert(leaf.as_ref(), authorized, auth_error).map_err(|e| ("certificate", vec![e]))?;
    v["osTrusted"] = json!(os_trusted);
    v["osError"] = json!(os_error);
    v["tcpMs"] = json!(tcp_ms);
    v["handshakeMs"] = json!(handshake_ms);
    v["protocol"] = json!(protocol);
    v["alpn"] = json!(alpn);
    v["cipher"] = json!(cipher);
    v["chainLength"] = json!(certs.len());
    v["chain"] = json!(certs
        .iter()
        .map(|c| chain_entry(c.as_ref()))
        .collect::<Vec<_>>());
    v["trustStore"] = json!("Mozilla root list (webpki-roots)");
    Ok(v)
}

/// Whether macOS trusts the chain for `host`, as other programs on this Mac would judge it, and
/// why not. Run off the async threads: the system's evaluation blocks, and may look up
/// revocation.
async fn verify_with_os(
    certs: Vec<tokio_rustls::rustls::pki_types::CertificateDer<'static>>,
    host: String,
) -> (bool, String) {
    use tokio_rustls::rustls::client::danger::ServerCertVerifier;
    use tokio_rustls::rustls::pki_types::{ServerName, UnixTime};
    let judged = tokio::task::spawn_blocking(move || {
        // ring, as installed in `serve` (see the note there)
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier =
            rustls_platform_verifier::Verifier::new(provider).map_err(|e| attempt::describe(&e))?;
        let name = ServerName::try_from(host).map_err(|e| attempt::describe(&e))?;
        verifier
            .verify_server_cert(&certs[0], &certs[1..], &name, &[], UnixTime::now())
            .map(|_| ())
            .map_err(|e| cert_error(&e))
    })
    .await;
    match judged {
        Ok(Ok(())) => (true, String::new()),
        Ok(Err(e)) => (false, e),
        Err(e) => (false, attempt::describe(&e)),
    }
}

/// Why a chain was not trusted, in words: the verifier's own reason without rustls' wrapping
/// (`invalid peer certificate: Other(OtherError(…))`), the usual ones said plainly.
fn cert_error(e: &tokio_rustls::rustls::Error) -> String {
    use tokio_rustls::rustls::{CertificateError, Error};
    match e {
        Error::InvalidCertificate(CertificateError::UnknownIssuer) => {
            "issued by a CA it does not know".into()
        }
        Error::InvalidCertificate(CertificateError::Other(o)) => {
            let why = o.to_string();
            match why.as_str() {
                "CaUsedAsEndEntity" => {
                    "self-signed: a CA certificate served as the server's own".into()
                }
                _ => why,
            }
        }
        // rustls says these in UNIX seconds; the dates and how long ago read better
        Error::InvalidCertificate(CertificateError::ExpiredContext { time, not_after }) => {
            let (now, end) = (time.as_secs() as i64, not_after.as_secs() as i64);
            format!("expired on {} ({} ago)", human_date(end), span(now - end))
        }
        Error::InvalidCertificate(CertificateError::NotValidYetContext { time, not_before }) => {
            let (now, start) = (time.as_secs() as i64, not_before.as_secs() as i64);
            format!(
                "not valid until {} (in {})",
                human_date(start),
                span(start - now)
            )
        }
        Error::InvalidCertificate(CertificateError::Expired) => "expired".into(),
        Error::InvalidCertificate(CertificateError::NotValidYet) => "not valid yet".into(),
        Error::InvalidCertificate(c) => c.to_string(),
        other => attempt::describe(other),
    }
}

/// A moment in unix seconds as a date and time in UTC (`2024-12-01 10:00 UTC`).
fn human_date(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| format!("{secs} (unix seconds)"))
}

/// A length of time in its largest whole unit: `3 days`, `5 hours`, `1 minute`.
fn span(secs: i64) -> String {
    let secs = secs.max(0);
    let (n, unit) = match secs {
        s if s >= 86_400 => (s / 86_400, "day"),
        s if s >= 3_600 => (s / 3_600, "hour"),
        s if s >= 60 => (s / 60, "minute"),
        s => (s, "second"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// One certificate of the chain as served: whom it is for and who issued it.
fn chain_entry(der: &[u8]) -> Value {
    use x509_parser::prelude::*;
    match X509Certificate::from_der(der) {
        Ok((_, c)) => {
            json!({ "subject": common_name(c.subject()), "issuer": common_name(c.issuer()) })
        }
        Err(_) => json!({ "subject": "(unreadable)", "issuer": "" }),
    }
}

/// A name's common name, else the whole name written out.
fn common_name(n: &x509_parser::x509::X509Name<'_>) -> String {
    n.iter_common_name()
        .next()
        .and_then(|a| a.as_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| n.to_string())
}

fn verify_chain(
    roots: &tokio_rustls::rustls::RootCertStore,
    certs: &[tokio_rustls::rustls::pki_types::CertificateDer<'_>],
    host: &str,
) -> (bool, String) {
    use tokio_rustls::rustls::client::verify_server_cert_signed_by_trust_anchor;
    use tokio_rustls::rustls::client::verify_server_name;
    use tokio_rustls::rustls::pki_types::{ServerName, UnixTime};
    use tokio_rustls::rustls::server::ParsedCertificate;

    let leaf = match ParsedCertificate::try_from(&certs[0]) {
        Ok(p) => p,
        Err(e) => return (false, crate::server::attempt::describe(&e)),
    };
    let now = UnixTime::now();
    // ring, as installed in `serve` (see the note there)
    #[allow(deprecated)]
    let algs = rustls::crypto::ring::default_provider()
        .signature_verification_algorithms
        .all;
    if let Err(e) = verify_server_cert_signed_by_trust_anchor(&leaf, roots, &certs[1..], now, algs)
    {
        return (false, cert_error(&e));
    }
    if let Ok(sn) = ServerName::try_from(host.to_string()) {
        if let Err(e) = verify_server_name(&leaf, &sn) {
            return (false, cert_error(&e));
        }
    }
    (true, String::new())
}

fn parse_cert(der: &[u8], authorized: bool, auth_error: String) -> Result<Value, String> {
    use x509_parser::prelude::*;

    let (_, cert) =
        X509Certificate::from_der(der).map_err(|e| crate::server::attempt::describe(&e))?;
    let subject = common_name(cert.subject());
    let issuer = cert
        .issuer()
        .iter_common_name()
        .next()
        .and_then(|a| a.as_str().ok())
        .unwrap_or("")
        .to_string();

    let not_before = cert.validity().not_before;
    let not_after = cert.validity().not_after;
    let valid_from = not_before.to_rfc2822().unwrap_or_default();
    let valid_to = not_after.to_rfc2822().unwrap_or_default();

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (expired, seconds_left, days_left) = expiry(not_after.timestamp(), now_secs);

    let mut alt_names = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            match name {
                GeneralName::DNSName(d) => alt_names.push(format!("DNS:{d}")),
                GeneralName::IPAddress(b) => {
                    if let Some(ip) = ip_of(b) {
                        alt_names.push(format!("IP:{ip}"));
                    }
                }
                _ => {}
            }
        }
    }

    Ok(json!({
        "ok": true,
        "subject": subject,
        "issuer": issuer,
        "validFrom": valid_from,
        "validTo": valid_to,
        "validFromIso": iso(not_before.timestamp()),
        "validToIso": iso(not_after.timestamp()),
        "validToRelative": attempt::relative(now_secs - not_after.timestamp()),
        "expired": expired,
        "secondsLeft": seconds_left,
        "daysLeft": days_left,
        "altNames": alt_names.join(", "),
        "authorized": authorized,
        "authError": auth_error,
    }))
}

/// Whether a certificate valid until `not_after` has expired at `now` (unix seconds), the seconds
/// left (negative once expired), and the whole days left, rounded down: 10 hours left is 0 days
/// and not expired; 10 hours past is -1 days and expired. A day count alone cannot tell those apart.
fn expiry(not_after: i64, now: i64) -> (bool, i64, i64) {
    let left = not_after - now;
    (left < 0, left, left.div_euclid(86400))
}

/// An IP address SAN's bytes as an address.
fn ip_of(b: &[u8]) -> Option<std::net::IpAddr> {
    match b.len() {
        4 => Some(std::net::IpAddr::from(<[u8; 4]>::try_from(b).ok()?)),
        16 => Some(std::net::IpAddr::from(<[u8; 16]>::try_from(b).ok()?)),
        _ => None,
    }
}

fn iso(secs: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// Trusts any certificate: Diag inspects certs whatever they are, and WS/SSE's "Skip certificate
/// check" reaches self-signed dev servers with it.
#[derive(Debug)]
pub(crate) struct AcceptAll;

impl tokio_rustls::rustls::client::danger::ServerCertVerifier for AcceptAll {
    fn verify_server_cert(
        &self,
        _end_entity: &tokio_rustls::rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[tokio_rustls::rustls::pki_types::CertificateDer<'_>],
        _server_name: &tokio_rustls::rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: tokio_rustls::rustls::pki_types::UnixTime,
    ) -> Result<tokio_rustls::rustls::client::danger::ServerCertVerified, tokio_rustls::rustls::Error>
    {
        Ok(tokio_rustls::rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &tokio_rustls::rustls::pki_types::CertificateDer<'_>,
        _dss: &tokio_rustls::rustls::DigitallySignedStruct,
    ) -> Result<
        tokio_rustls::rustls::client::danger::HandshakeSignatureValid,
        tokio_rustls::rustls::Error,
    > {
        Ok(tokio_rustls::rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &tokio_rustls::rustls::pki_types::CertificateDer<'_>,
        _dss: &tokio_rustls::rustls::DigitallySignedStruct,
    ) -> Result<
        tokio_rustls::rustls::client::danger::HandshakeSignatureValid,
        tokio_rustls::rustls::Error,
    > {
        Ok(tokio_rustls::rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<tokio_rustls::rustls::SignatureScheme> {
        use tokio_rustls::rustls::SignatureScheme::*;
        vec![
            RSA_PKCS1_SHA256,
            RSA_PKCS1_SHA384,
            RSA_PKCS1_SHA512,
            ECDSA_NISTP256_SHA256,
            ECDSA_NISTP384_SHA384,
            RSA_PSS_SHA256,
            RSA_PSS_SHA384,
            RSA_PSS_SHA512,
            ED25519,
        ]
    }
}

#[derive(Deserialize)]
struct DnsReq {
    host: Option<String>,
}

async fn dns(Json(req): Json<DnsReq>) -> Json<Value> {
    // a pasted URL or `host:port` asks about the name in it
    let (host, _) = split_target(&req.host.unwrap_or_default());
    if host.is_empty() {
        return Json(json!({ "ok": false, "error": "host required" }));
    }
    // The machine's own resolver settings, so internal names resolve as they do for other
    // programs; public DNS only when those settings cannot be read.
    let system = TokioResolver::builder_tokio().and_then(|b| b.build());
    let (resolver, resolver_name) = match system {
        Ok(r) => (r, "system DNS servers"),
        Err(_) => match TokioResolver::builder_with_config(
            ResolverConfig::udp_and_tcp(&GOOGLE),
            TokioRuntimeProvider::default(),
        )
        .build()
        {
            Ok(r) => (r, "Google public DNS (system settings unreadable)"),
            Err(e) => {
                return Json(json!({ "ok": false, "error": format!("no DNS resolver: {e}") }))
            }
        },
    };

    let att = Attempt::start(
        "DNS",
        &format!("dns://{host}"),
        HashMap::new(),
        Value::Null,
        0,
    );
    let fqdn = absolute(&host);
    // every record type and this machine's own lookup at once: a slow or failing server costs
    // one timeout, not one per type
    // each within its own time, so a server that never answers ends as TIMEOUT after
    // DNS_TIMEOUT_MS rather than after the resolver's own retries (10-20 s)
    let (a, aaaa, cname, mx, os) = tokio::join!(
        within(resolver.ipv4_lookup(fqdn.as_str())),
        within(resolver.ipv6_lookup(fqdn.as_str())),
        within(resolver.lookup(fqdn.as_str(), RecordType::CNAME)),
        within(resolver.mx_lookup(fqdn.as_str())),
        // what programs on this machine get (hosts file, VPN split DNS, mDNS included)
        timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((host.as_str(), 0))
        ),
    );

    let mut errors: HashMap<&str, Value> = HashMap::new();
    let mut take = |ty: &'static str, r: Result<Vec<Value>, NetError>| match r {
        Ok(v) => v,
        Err(e) => {
            let err = lookup_error(&e);
            // most names have no CNAME: that is an answer, not a failure
            if !(ty == "CNAME" && matches!(err["code"].as_str(), Some("NODATA" | "NXDOMAIN"))) {
                errors.insert(ty, err);
            }
            vec![]
        }
    };
    // each record of the type asked for, as JSON; a CNAME the resolver followed is skipped
    let records = |r: Result<Lookup, NetError>, pick: &dyn Fn(&RData) -> Option<Value>| {
        r.map(|l| {
            l.answers()
                .iter()
                .filter_map(|rec| pick(&rec.data))
                .collect()
        })
    };
    let a = take(
        "A",
        records(a, &|d| match d {
            RData::A(ip) => Some(json!(ip.0.to_string())),
            _ => None,
        }),
    );
    let aaaa = take(
        "AAAA",
        records(aaaa, &|d| match d {
            RData::AAAA(ip) => Some(json!(ip.0.to_string())),
            _ => None,
        }),
    );
    let cname = take(
        "CNAME",
        records(cname, &|d| match d {
            RData::CNAME(c) => Some(json!(c.0.to_utf8())),
            _ => None,
        }),
    );
    let mx = take(
        "MX",
        records(mx, &|d| match d {
            RData::MX(m) => {
                Some(json!({ "exchange": m.exchange.to_utf8(), "priority": m.preference }))
            }
            _ => None,
        }),
    );
    let os = match os {
        Ok(Ok(addrs)) => {
            json!({ "ok": true, "addresses": unique_ips(addrs.map(|a| a.ip().to_string())) })
        }
        Ok(Err(e)) => json!({ "ok": false, "error": attempt::describe(&e) }),
        Err(_) => json!({ "ok": false, "error": "no answer within 5 s" }),
    };

    let (ok, error) = dns_verdict(
        !a.is_empty() || !aaaa.is_empty() || !cname.is_empty(),
        os["ok"].as_bool() == Some(true),
        &errors,
    );
    let (detail, log) = if ok {
        (Value::Null, Value::Null)
    } else {
        let (mut detail, mut log) = att.server_refused("dns", dns_chain(&errors, &os), "dns");
        detail["message"] = error.clone();
        detail["hints"] = json!([dns_advice(&errors)]);
        log["error"] = detail.clone();
        (detail, log)
    };
    Json(json!({
        "ok": ok,
        "error": error,
        "detail": detail,
        "log": log,
        "ms": att.elapsed_ms(),
        "resolver": resolver_name,
        "A": a, "AAAA": aaaa, "CNAME": cname, "MX": mx,
        "errors": errors,
        "os": os,
    }))
}

/// A lookup given at most [`DNS_TIMEOUT_MS`]; past that it fails as a timeout.
async fn within<T>(
    lookup: impl std::future::Future<Output = Result<T, NetError>>,
) -> Result<T, NetError> {
    timeout(Duration::from_millis(DNS_TIMEOUT_MS), lookup)
        .await
        .unwrap_or(Err(NetError::Timeout))
}

/// `host` as an absolute name (`example.com.`), so the resolver never appends a search domain.
/// An IP literal is left as it is.
fn absolute(host: &str) -> String {
    if host.ends_with('.') || host.parse::<std::net::IpAddr>().is_ok() {
        host.to_string()
    } else {
        format!("{host}.")
    }
}

/// Addresses in order without repeats (`dedup` alone only drops neighbours).
fn unique_ips(ips: impl Iterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = ips.collect();
    v.sort();
    v.dedup();
    v
}

/// What each lookup said, record types with the same answer on one line (`A, AAAA: NXDOMAIN`),
/// and one line for this machine's resolver.
fn dns_chain(errors: &HashMap<&str, Value>, os: &Value) -> Vec<String> {
    let mut lines: Vec<(Vec<&str>, String)> = Vec::new();
    for t in ["A", "AAAA", "CNAME"] {
        let Some(e) = errors.get(t) else { continue };
        let said = format!(
            "{} {}",
            e["code"].as_str().unwrap_or(""),
            e["message"].as_str().unwrap_or("")
        )
        .trim()
        .to_string();
        match lines.iter_mut().find(|(_, s)| *s == said) {
            Some((types, _)) => types.push(t),
            None => lines.push((vec![t], said)),
        }
    }
    let mut out: Vec<String> = lines
        .into_iter()
        .map(|(types, said)| format!("{}: {said}", types.join(", ")))
        .collect();
    if let Some(e) = os["error"].as_str() {
        out.push(format!("this machine's resolver: {e}"));
    }
    out
}

/// The next thing worth trying when a name did not resolve, from the A (else AAAA) code.
fn dns_advice(errors: &HashMap<&str, Value>) -> String {
    let code = ["A", "AAAA"]
        .iter()
        .find_map(|t| errors.get(t).and_then(|e| e["code"].as_str()))
        .unwrap_or("");
    match code {
        "NXDOMAIN" => "No such name in DNS. Check the spelling, and whether the name is internal-only and needs a VPN or a private resolver.",
        "NODATA" => "The name exists but has no address records. It may only carry records this lookup does not request.",
        "SERVFAIL" | "REFUSED" | "TIMEOUT" => "The DNS server itself failed to answer. Retry, then check the DNS servers this machine uses (and the VPN, if the name is internal).",
        _ => "Enter a bare hostname without a scheme or path, for example api.example.com.",
    }
    .to_string()
}

/// One failed lookup: the code (`NXDOMAIN`: the name does not exist; `NODATA`: it exists
/// without records of this type; `SERVFAIL`, `REFUSED`, `TIMEOUT`, `ERROR`) and the message.
fn lookup_error(e: &NetError) -> Value {
    let code = match e {
        NetError::Dns(DnsError::NoRecordsFound(NoRecords { response_code, .. })) => {
            match response_code {
                ResponseCode::NoError => "NODATA".to_string(),
                ResponseCode::NXDomain => "NXDOMAIN".to_string(),
                ResponseCode::ServFail => "SERVFAIL".to_string(),
                ResponseCode::Refused => "REFUSED".to_string(),
                other => other.to_string().to_uppercase(),
            }
        }
        NetError::Dns(DnsError::ResponseCode(rc)) => rc.to_string().to_uppercase(),
        NetError::Timeout => "TIMEOUT".to_string(),
        _ => "ERROR".to_string(),
    };
    let message = match e {
        NetError::Dns(DnsError::NoRecordsFound(NoRecords { query, .. })) => {
            format!(
                "no {} record for {}",
                query.query_type(),
                query.name().to_utf8().trim_end_matches('.')
            )
        }
        _ => attempt::describe(e),
    };
    json!({ "code": code, "message": message })
}

/// Whether the name resolved, and if not, the error to show: an address record or this machine's
/// own resolver answering counts. A name with no address records (NODATA on A and AAAA) is
/// reported as such rather than as missing.
fn dns_verdict(any_record: bool, os_ok: bool, errors: &HashMap<&str, Value>) -> (bool, Value) {
    if any_record || os_ok {
        return (true, Value::Null);
    }
    let code = |t: &str| errors.get(t).and_then(|e| e["code"].as_str()).unwrap_or("");
    let msg = match (code("A"), code("AAAA")) {
        ("NXDOMAIN", _) | (_, "NXDOMAIN") => "NXDOMAIN: no such name".to_string(),
        ("NODATA", "NODATA") => {
            "NODATA: the name exists but has no A, AAAA or CNAME record".to_string()
        }
        _ => errors
            .get("A")
            .or_else(|| errors.get("AAAA"))
            .and_then(|e| e["message"].as_str())
            .unwrap_or("not resolved")
            .to_string(),
    };
    (false, json!(msg))
}

#[derive(Deserialize)]
struct PingReq {
    url: Option<String>,
}

async fn ping(Json(req): Json<PingReq>) -> Json<Value> {
    let url = req.url.unwrap_or_default();
    let lower = url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Json(json!({ "ok": false, "error": "url must be http(s)://" }));
    }
    // said in words here, rather than as the client's "Parsed Url is not a valid Uri"
    if let Err(e) = url::Url::parse(&url) {
        return Json(json!({ "ok": false, "error": format!("not a valid URL: {e}") }));
    }
    let client = match reqwest::Client::builder()
        .user_agent(crate::server::protocols::http::user_agent())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(PING_TIMEOUT_MS))
        .build()
    {
        Ok(c) => c,
        Err(e) => return Json(json!({ "ok": false, "error": attempt::describe(&e) })),
    };
    let att = Attempt::start("GET", &url, HashMap::new(), Value::Null, 0);
    match client.get(&url).send().await {
        Ok(r) => {
            let status = r.status().as_u16();
            let ms = att.elapsed_ms();
            let location = r
                .headers()
                .get(reqwest::header::LOCATION)
                .map(|v| String::from_utf8_lossy(v.as_bytes()).to_string());
            let headers: HashMap<String, String> = r
                .headers()
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_string(),
                        String::from_utf8_lossy(v.as_bytes()).to_string(),
                    )
                })
                .collect();
            // the body is not read: the status is the health result
            let log = att.succeeded(Reply {
                status,
                headers: &headers,
                trailers: None,
                body: Value::Null,
                bytes: 0,
            });
            Json(json!({
                "ok": true,
                "status": status,
                "verdict": health_verdict(status),
                "location": location,
                "ms": ms,
                "log": log,
            }))
        }
        Err(e) => {
            let timed_out = e.is_timeout();
            let e = e.without_url();
            let (detail, log) = att.failed("network", &e, timed_out, PING_TIMEOUT_MS).await;
            let msg = if timed_out {
                "timeout".to_string()
            } else {
                attempt::describe(&e)
            };
            Json(
                json!({ "ok": false, "error": msg, "ms": att.elapsed_ms(), "detail": detail, "log": log }),
            )
        }
    }
}

/// How the health board reads a status: `healthy` (1xx/2xx), `redirect` (3xx: the endpoint
/// moved, which is not the same as healthy), or `unhealthy` (4xx/5xx).
fn health_verdict(status: u16) -> &'static str {
    match status {
        300..=399 => "redirect",
        100..=299 => "healthy",
        _ => "unhealthy",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_internationalised_host_is_checked_in_its_ascii_form() {
        assert_eq!(
            split_target("https://例子.测试/health"),
            ("xn--fsqu00a.xn--0zwm56d".to_string(), Some(443))
        );
        assert_eq!(
            split_target("例子.测试:8443"),
            ("xn--fsqu00a.xn--0zwm56d".to_string(), Some(8443))
        );
        assert_eq!(split_target("api.example.com").0, "api.example.com");
        assert_eq!(split_target("[::1]:80"), ("::1".to_string(), Some(80)));
    }

    #[test]
    fn an_expired_certificate_says_when_in_dates() {
        use tokio_rustls::rustls::pki_types::UnixTime;
        use tokio_rustls::rustls::{CertificateError, Error};
        let at = |s: u64| UnixTime::since_unix_epoch(std::time::Duration::from_secs(s));
        // 2024-12-01 10:00 UTC, three days before the check
        let e = Error::InvalidCertificate(CertificateError::ExpiredContext {
            time: at(1_733_047_200 + 3 * 86_400 + 60),
            not_after: at(1_733_047_200),
        });
        assert_eq!(
            cert_error(&e),
            "expired on 2024-12-01 10:00 UTC (3 days ago)"
        );
        let e = Error::InvalidCertificate(CertificateError::NotValidYetContext {
            time: at(1_733_047_200 - 7_200),
            not_before: at(1_733_047_200),
        });
        assert_eq!(
            cert_error(&e),
            "not valid until 2024-12-01 10:00 UTC (in 2 hours)"
        );
    }

    #[test]
    fn a_redirect_is_not_healthy() {
        assert_eq!(health_verdict(200), "healthy");
        assert_eq!(health_verdict(204), "healthy");
        assert_eq!(health_verdict(301), "redirect");
        assert_eq!(health_verdict(308), "redirect");
        assert_eq!(health_verdict(404), "unhealthy");
        assert_eq!(health_verdict(503), "unhealthy");
    }

    #[test]
    fn an_ipv6_literal_gets_brackets() {
        assert_eq!(host_port("example.test", 443), "example.test:443");
        assert_eq!(host_port("::1", 80), "[::1]:80");
        assert_eq!(host_port("[::1]", 80), "[::1]:80");
    }

    #[test]
    fn a_missing_name_fails_with_its_code() {
        let mut errors = HashMap::new();
        errors.insert("A", json!({ "code": "NXDOMAIN", "message": "no record" }));
        errors.insert(
            "AAAA",
            json!({ "code": "NXDOMAIN", "message": "no record" }),
        );
        let (ok, err) = dns_verdict(false, false, &errors);
        assert!(!ok);
        assert!(err.as_str().unwrap().starts_with("NXDOMAIN"), "{err}");

        let mut nodata = HashMap::new();
        nodata.insert("A", json!({ "code": "NODATA", "message": "" }));
        nodata.insert("AAAA", json!({ "code": "NODATA", "message": "" }));
        assert!(dns_verdict(false, false, &nodata)
            .1
            .as_str()
            .unwrap()
            .starts_with("NODATA"));

        let mut other = HashMap::new();
        other.insert(
            "A",
            json!({ "code": "TIMEOUT", "message": "request timed out" }),
        );
        assert_eq!(
            dns_verdict(false, false, &other).1,
            json!("request timed out")
        );
    }

    #[test]
    fn repeated_addresses_are_dropped_even_when_apart() {
        let ips = ["10.0.0.2", "::1", "10.0.0.2", "::1"]
            .iter()
            .map(|s| s.to_string());
        assert_eq!(
            unique_ips(ips),
            vec!["10.0.0.2".to_string(), "::1".to_string()]
        );
    }

    #[test]
    fn a_dns_failure_names_each_lookup_and_what_to_try() {
        let mut errors = HashMap::new();
        errors.insert(
            "A",
            json!({ "code": "NXDOMAIN", "message": "no record found" }),
        );
        errors.insert(
            "MX",
            json!({ "code": "NXDOMAIN", "message": "no record found" }),
        );
        errors.insert(
            "AAAA",
            json!({ "code": "NXDOMAIN", "message": "no record found" }),
        );
        let chain = dns_chain(
            &errors,
            &json!({ "ok": false, "error": "nodename nor servname provided" }),
        );
        assert_eq!(
            chain,
            vec![
                "A, AAAA: NXDOMAIN no record found".to_string(),
                "this machine's resolver: nodename nor servname provided".to_string()
            ]
        );
        assert!(dns_advice(&errors).starts_with("No such name"));
        assert!(dns_advice(&HashMap::new()).contains("bare hostname"));
    }

    #[test]
    fn a_certificate_in_its_last_day_is_not_expired() {
        let now = 1_700_000_000;
        // ten hours left: no whole day, and not expired
        assert_eq!(expiry(now + 10 * 3600, now), (false, 36_000, 0));
        // ten hours past: expired, and a day short
        assert_eq!(expiry(now - 10 * 3600, now), (true, -36_000, -1));
        assert_eq!(expiry(now + 30 * 86400 + 5, now).2, 30);
        assert!(!expiry(now, now).0);
    }

    #[test]
    fn a_pasted_url_or_host_and_port_is_split() {
        let t = |s: &str| split_target(s);
        assert_eq!(
            t("https://api.x.com/health?a=1"),
            ("api.x.com".into(), Some(443))
        );
        assert_eq!(t("HTTP://api.x.com"), ("api.x.com".into(), Some(80)));
        assert_eq!(t("api.x.com:8443"), ("api.x.com".into(), Some(8443)));
        assert_eq!(
            t("https://u:p@api.x.com:9443/x"),
            ("api.x.com".into(), Some(9443))
        );
        assert_eq!(t("[::1]:8443"), ("::1".into(), Some(8443)));
        assert_eq!(t("::1"), ("::1".into(), None));
        assert_eq!(t("  example.com "), ("example.com".into(), None));
    }

    #[test]
    fn ip_address_alt_names_are_read() {
        assert_eq!(ip_of(&[127, 0, 0, 1]).unwrap().to_string(), "127.0.0.1");
        let mut v6 = [0u8; 16];
        v6[15] = 1;
        assert_eq!(ip_of(&v6).unwrap().to_string(), "::1");
        assert!(ip_of(&[1, 2, 3]).is_none());
    }

    #[test]
    fn certificate_dates_are_iso() {
        assert_eq!(iso(1_428_883_199).as_deref(), Some("2015-04-12T23:59:59Z"));
    }

    #[test]
    fn dns_queries_are_absolute_so_no_search_domain_is_added() {
        assert_eq!(absolute("example.com"), "example.com.");
        assert_eq!(absolute("example.com."), "example.com.");
        assert_eq!(absolute("10.0.0.1"), "10.0.0.1");
        assert_eq!(absolute("::1"), "::1");
    }

    #[tokio::test]
    async fn a_failed_ping_keeps_no_query_secret_in_its_record() {
        let Json(out) = ping(Json(PingReq {
            url: Some("http://127.0.0.1:9/h?token=s3cret".into()),
        }))
        .await;
        assert_eq!(out["ok"], false);
        assert!(
            !out["error"].to_string().contains("s3cret")
                && !out["detail"]["chain"].to_string().contains("s3cret"),
            "{out}"
        );
    }

    #[test]
    fn a_name_resolves_if_any_record_or_the_os_answers() {
        let errors = HashMap::new();
        assert!(dns_verdict(true, false, &errors).0);
        assert!(dns_verdict(false, true, &errors).0);
        assert!(!dns_verdict(false, false, &errors).0);
    }
}
