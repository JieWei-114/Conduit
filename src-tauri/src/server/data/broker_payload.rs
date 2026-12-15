//! How a Kafka record's or a Pulsar message's bytes are shown: text when they are UTF-8, base64
//! otherwise; the Confluent Schema Registry framing named with its schema id; and, when the person
//! gave a .proto file and a message type, the bytes decoded as that message (proto3 JSON).

use std::path::{Path, PathBuf};

use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

/// How long the refused-port check waits for each address: a refusal comes back at once, so this
/// only bounds an address that does not answer (that case is left to the client's own timeout).
const REFUSED_CHECK: std::time::Duration = std::time::Duration::from_secs(3);

/// The cause chain a connection that every broker address refused gets: the words the failure
/// diagnosis reads as a refusal, as the probe says it.
pub fn refused_chain() -> Vec<String> {
    vec!["tcp connect error".into(), "Connection refused".into()]
}

/// Whether every address of every `(host, port)` refuses a TCP connection outright. A broker
/// client (librdkafka, pulsar-rs) retries a refused address until its own timeout, 10 to 15 s,
/// and then reports only that it timed out; this says "refused" at once, as the probe does. Any
/// address that accepts, does not answer, or does not resolve makes it false: then the client's
/// own answer stands.
pub async fn all_refused(targets: &[(String, u16)]) -> bool {
    use tokio::net::{lookup_host, TcpStream};
    use tokio::time::timeout;
    if targets.is_empty() {
        return false;
    }
    let mut tries = Vec::new();
    for (host, port) in targets {
        let Ok(Ok(addrs)) = timeout(REFUSED_CHECK, lookup_host((host.as_str(), *port))).await
        else {
            return false;
        };
        tries.extend(addrs);
    }
    if tries.is_empty() {
        return false;
    }
    let results = futures_util::future::join_all(
        tries
            .iter()
            .map(|a| async move { timeout(REFUSED_CHECK, TcpStream::connect(a)).await }),
    )
    .await;
    results
        .iter()
        .all(|r| matches!(r, Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused))
}

/// How long `op` runs before the refused-port check starts. A broker that answers finishes most
/// calls within this, so they open no extra connection (each probe is a connect-and-close the
/// broker logs, and a TLS port logs as a reset handshake); a refused address costs only this
/// much more before it is said.
const REFUSED_CHECK_AFTER: std::time::Duration = std::time::Duration::from_millis(300);

/// Run `op`, unless every broker address refuses connections first: then `Err` with
/// [`refused_chain`] at once, instead of waiting out the client's retries. The check starts only
/// once `op` has run [`REFUSED_CHECK_AFTER`] without finishing. On a refusal `op` is dropped; a
/// blocking client call it was awaiting (librdkafka in `spawn_blocking`) still runs out its own
/// timeout on its thread, with nothing waiting for it.
pub async fn unless_refused<F: std::future::Future>(
    targets: Vec<(String, u16)>,
    op: F,
) -> Result<F::Output, Vec<String>> {
    let refused = async {
        tokio::time::sleep(REFUSED_CHECK_AFTER).await;
        if all_refused(&targets).await {
            refused_chain()
        } else {
            std::future::pending().await
        }
    };
    tokio::select! {
        out = op => Ok(out),
        chain = refused => Err(chain),
    }
}

/// The `(host, port)` of each comma-separated entry of a broker list: `host:port` (Kafka brokers,
/// each may carry its listener's scheme as librdkafka accepts: `PLAINTEXT://a:9092,SSL://b:9093`)
/// or a URL (a Pulsar service URL, which may name several hosts: `pulsar://a:6650,b:6650`);
/// `default_port` when one gives none. When any entry cannot be read the list is empty: a check
/// that knew only some of the addresses could call every broker refused while another answers.
pub fn broker_targets(list: &str, default_port: u16) -> Vec<(String, u16)> {
    let entry = |hp: &str| -> Option<Option<(String, u16)>> {
        let hp = hp.trim();
        let hp = hp.split_once("://").map_or(hp, |(_, r)| r);
        let hp = hp.split(['/', '?']).next().unwrap_or("");
        let hp = hp.rsplit_once('@').map_or(hp, |(_, h)| h);
        if hp.is_empty() {
            // `a:9092,` or a trailing `/`: nothing named there
            return Some(None);
        }
        if let Some(v6) = hp.strip_prefix('[') {
            let (h, after) = v6.split_once(']')?;
            let port = match after.strip_prefix(':') {
                Some(p) => p.parse().ok()?,
                None if after.is_empty() => default_port,
                None => return None,
            };
            return Some(Some((h.to_string(), port)));
        }
        match hp.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() => Some(Some((h.to_string(), p.parse().ok()?))),
            Some(_) => None,
            None => Some(Some((hp.to_string(), default_port))),
        }
    };
    let mut out = Vec::new();
    for hp in list.trim().split(',') {
        match entry(hp) {
            Some(Some(t)) => out.push(t),
            Some(None) => {}
            None => return Vec::new(),
        }
    }
    out
}

/// The schema id of bytes framed for the Confluent Schema Registry: a zero byte, then the id as a
/// 4-byte big-endian number, then the Avro, Protobuf or JSON Schema data.
fn schema_id(b: &[u8]) -> Option<u32> {
    (b.len() >= 5 && b[0] == 0).then(|| u32::from_be_bytes([b[1], b[2], b[3], b[4]]))
}

/// Bytes as a record shows them: `null` when absent, the text when it is UTF-8, otherwise
/// base64 with a hex preview and a note saying so (lossy text would hide what was sent). Bytes in
/// the Schema Registry framing are binary whatever they decode as: their note names the schema id.
pub fn bytes_view(bytes: Option<&[u8]>) -> Value {
    const HEX_PREVIEW: usize = 64;
    let Some(b) = bytes else {
        return json!({ "text": Value::Null, "encoding": Value::Null });
    };
    let framed = schema_id(b);
    if framed.is_none() {
        if let Ok(s) = std::str::from_utf8(b) {
            return json!({ "text": s, "encoding": "utf8" });
        }
    }
    let hex: String = b
        .iter()
        .take(HEX_PREVIEW)
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    let more = if b.len() > HEX_PREVIEW { " …" } else { "" };
    let what = match framed {
        Some(id) => format!(
            "Schema Registry framing, schema id {id} (Avro, Protobuf or JSON Schema), {} bytes: shown as base64",
            b.len()
        ),
        None => format!("binary, {} bytes, not UTF-8: shown as base64", b.len()),
    };
    json!({
        "text": base64::engine::general_purpose::STANDARD.encode(b),
        "encoding": "base64",
        "schemaId": framed,
        "note": format!("{what}. Hex: {hex}{more}"),
    })
}

/// Decode values as this Protobuf message: a .proto file on this machine and the message's full
/// name. Its imports are looked for next to it.
#[derive(Deserialize, Clone, Debug, Default)]
pub struct ProtoAsk {
    #[serde(default)]
    pub file: String,
    #[serde(rename = "type", default)]
    pub message: String,
}

impl ProtoAsk {
    /// Whether the person asked for decoding at all (both fields blank: no).
    pub fn asked(&self) -> bool {
        !self.file.trim().is_empty() || !self.message.trim().is_empty()
    }
}

/// A message type to decode values as, loaded once for a stream.
pub struct ProtoDecoder {
    md: protobuf::reflect::MessageDescriptor,
    name: String,
}

fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(rest),
        None => PathBuf::from(p),
    }
}

impl ProtoDecoder {
    /// Blocking: the .proto and its imports are parsed from disk.
    pub fn load(ask: &ProtoAsk) -> Result<Self, String> {
        let file = ask.file.trim();
        let name = ask.message.trim().trim_start_matches('.').to_string();
        if file.is_empty() || name.is_empty() {
            return Err(
                "decoding as Protobuf needs both the .proto file and the message type".into(),
            );
        }
        let path = expand_home(file);
        if !path.is_absolute() || !path.is_file() {
            return Err(format!(
                "the .proto file {file} was not found: give its full path (from / or ~/)"
            ));
        }
        let root = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let rel = path
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let md = crate::server::protocols::grpc::load_descriptor(&root, &rel, &name)
            .map_err(|e| format!("{file}: {e}"))?;
        Ok(ProtoDecoder { md, name })
    }

    /// `bytes` as the message, in proto3 JSON. Bytes in the Schema Registry framing have the
    /// framing taken off first (the schema id, then the message indexes).
    pub fn decode(&self, bytes: &[u8]) -> Result<String, String> {
        let body = match schema_id(bytes) {
            Some(_) => skip_message_indexes(&bytes[5..])
                .ok_or("the Schema Registry framing is cut short")?,
            None => bytes,
        };
        let mut msg = self.md.new_instance();
        msg.merge_from_bytes_dyn(body)
            .map_err(|e| format!("not a {}: {e}", self.name))?;
        protobuf_json_mapping::print_to_string(&*msg).map_err(|e| e.to_string())
    }

    /// `view` (a [`bytes_view`]) with binary bytes decoded as the message when they are one;
    /// when they are not, the note says why and the base64 stays.
    pub fn apply(&self, bytes: Option<&[u8]>, mut view: Value) -> Value {
        let Some(b) = bytes else { return view };
        if view["encoding"] != "base64" {
            return view;
        }
        match self.decode(b) {
            Ok(text) => {
                view["text"] = json!(text);
                view["encoding"] = json!("protobuf");
                view["note"] = json!(match view["schemaId"].as_u64() {
                    Some(id) => format!("decoded as {} (schema id {id})", self.name),
                    None => format!("decoded as {}", self.name),
                });
            }
            Err(e) => {
                let before = view["note"].as_str().unwrap_or_default().to_string();
                view["note"] = json!(format!("{e}. {before}"));
            }
        }
        view
    }
}

/// The Protobuf data after the Schema Registry's message indexes: a zigzag varint count, then that
/// many indexes (a lone 0 stands for "the first message").
fn skip_message_indexes(b: &[u8]) -> Option<&[u8]> {
    fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *b.get(*at)?;
            *at += 1;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut at = 0;
    let count = varint(b, &mut at)?;
    // zigzag: the count is never negative
    let count = (count >> 1) as usize;
    for _ in 0..count {
        varint(b, &mut at)?;
    }
    b.get(at..)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_lists_and_service_urls_name_their_hosts() {
        assert_eq!(
            broker_targets("a:9092, b:9093", 9092),
            vec![("a".into(), 9092), ("b".into(), 9093)]
        );
        assert_eq!(
            broker_targets("pulsar+ssl://h1:6651,h2/", 6651),
            vec![("h1".into(), 6651), ("h2".into(), 6651)]
        );
        assert_eq!(
            broker_targets("[::1]:9094", 9092),
            vec![("::1".into(), 9094)]
        );
        assert!(broker_targets("", 9092).is_empty());
        // each Kafka entry with its listener's scheme, as librdkafka takes them
        assert_eq!(
            broker_targets(
                "PLAINTEXT://127.0.0.1:9999,PLAINTEXT://127.0.0.1:9094",
                9092
            ),
            vec![("127.0.0.1".into(), 9999), ("127.0.0.1".into(), 9094)]
        );
        assert_eq!(
            broker_targets("SASL_SSL://a:9093, b", 9092),
            vec![("a".into(), 9093), ("b".into(), 9092)]
        );
        // an entry that cannot be read leaves no list: the refused check must not judge by the rest
        assert!(broker_targets("127.0.0.1:9999,b:notaport", 9092).is_empty());
        assert!(broker_targets("127.0.0.1:9999,:9094", 9092).is_empty());
    }

    /// A broker list whose second broker answers is not "refused" because the first is: the
    /// second entry once lost its address to the first one's scheme.
    #[tokio::test]
    async fn a_list_with_schemes_waits_for_the_broker_that_answers() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = l.local_addr().unwrap().port();
        let closed = {
            let c = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            c.local_addr().unwrap().port()
        };
        let list = format!("PLAINTEXT://127.0.0.1:{closed},PLAINTEXT://127.0.0.1:{open}");
        assert!(!all_refused(&broker_targets(&list, 9092)).await);
        let only_closed = format!("PLAINTEXT://127.0.0.1:{closed}");
        assert!(all_refused(&broker_targets(&only_closed, 9092)).await);
    }

    /// A call that finishes quickly opens no probe connection: each one is a line in the
    /// broker's log.
    #[tokio::test]
    async fn a_quick_call_is_not_probed() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let r = unless_refused(vec![("127.0.0.1".into(), port)], async { 1 }).await;
        assert_eq!(r, Ok(1));
        let accepted =
            tokio::time::timeout(std::time::Duration::from_millis(600), l.accept()).await;
        assert!(accepted.is_err(), "the quick call was probed");
        // a slow one is: the probe connects while it runs
        let probed = tokio::spawn(async move {
            tokio::time::timeout(std::time::Duration::from_secs(3), l.accept())
                .await
                .is_ok()
        });
        let r = unless_refused(
            vec![("127.0.0.1".into(), port)],
            tokio::time::sleep(std::time::Duration::from_millis(800)),
        )
        .await;
        assert!(r.is_ok());
        assert!(probed.await.unwrap(), "the slow call was not probed");
    }

    /// A refused port fails at once with the probe's words, not after the client's 10-15 s of
    /// retries ending in "timed out" / "host is unreachable".
    #[tokio::test]
    async fn a_refused_port_is_said_at_once_and_an_open_one_is_left_to_the_client() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = l.local_addr().unwrap().port();
        let closed = {
            let c = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            c.local_addr().unwrap().port()
        };
        let began = std::time::Instant::now();
        let r = unless_refused(
            vec![("127.0.0.1".into(), closed)],
            tokio::time::sleep(std::time::Duration::from_secs(30)),
        )
        .await;
        assert_eq!(r.unwrap_err(), refused_chain());
        assert!(began.elapsed() < std::time::Duration::from_secs(2));
        assert!(!all_refused(&[("127.0.0.1".into(), open)]).await);
        // one address that accepts is enough to wait for the client
        assert!(!all_refused(&[("127.0.0.1".into(), closed), ("127.0.0.1".into(), open)]).await);
        let r = unless_refused(vec![("127.0.0.1".into(), open)], async { 7 }).await;
        assert_eq!(r, Ok(7));
        assert_eq!(
            crate::server::attempt::kind(&refused_chain(), false),
            "connect"
        );
    }

    #[test]
    fn a_missing_key_and_an_empty_key_differ() {
        assert_eq!(bytes_view(None)["text"], Value::Null);
        assert_eq!(bytes_view(Some(b""))["text"], "");
        assert_eq!(bytes_view(Some(b""))["encoding"], "utf8");
    }

    #[test]
    fn binary_payloads_are_base64_with_a_note() {
        let v = bytes_view(Some(&[0xff, 0x00, 0x10]));
        assert_eq!(v["encoding"], "base64");
        assert_eq!(v["text"], "/wAQ");
        let note = v["note"].as_str().unwrap();
        assert!(
            note.contains("3 bytes") && note.contains("ff 00 10"),
            "{note}"
        );
        assert_eq!(bytes_view(Some("héllo".as_bytes()))["text"], "héllo");
    }

    #[test]
    fn schema_registry_framing_names_its_schema_id_even_when_it_reads_as_text() {
        // a zero byte, id 7, then Avro bytes that happen to be ASCII
        let v = bytes_view(Some(&[0, 0, 0, 0, 7, b'h', b'i']));
        assert_eq!(v["encoding"], "base64");
        assert_eq!(v["schemaId"], 7);
        assert!(v["note"].as_str().unwrap().contains("schema id 7"));
        assert_eq!(schema_id(&[0, 0, 0]), None, "too short to be framed");
    }

    #[test]
    fn values_decode_as_the_protobuf_message_with_or_without_the_framing() {
        let dir = crate::server::scratch::Scratch::new("conduit-proto", "");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("order.proto");
        std::fs::write(
            &file,
            "syntax = \"proto3\";\npackage shop;\nmessage Order { string id = 1; int32 qty = 2; }\n",
        )
        .unwrap();
        let d = ProtoDecoder::load(&ProtoAsk {
            file: file.to_string_lossy().into_owned(),
            message: "shop.Order".into(),
        })
        .unwrap();
        // id "a1", qty 3
        let raw = [0x0a, 0x02, b'a', b'1', 0x10, 0x03];
        let json: Value = serde_json::from_str(&d.decode(&raw).unwrap()).unwrap();
        assert_eq!(json, json!({ "id": "a1", "qty": 3 }));
        // framed: schema id 9, message indexes [0] written as a lone 0
        let mut framed = vec![0, 0, 0, 0, 9, 0];
        framed.extend_from_slice(&raw);
        let view = d.apply(Some(&framed), bytes_view(Some(&framed)));
        assert_eq!(view["encoding"], "protobuf");
        assert!(view["note"].as_str().unwrap().contains("schema id 9"));
        // bytes that are not the message keep their base64, and say why
        let bad = [0xff, 0xff, 0xff];
        let view = d.apply(Some(&bad), bytes_view(Some(&bad)));
        assert_eq!(view["encoding"], "base64");
        assert!(view["note"].as_str().unwrap().contains("not a shop.Order"));
        assert!(ProtoDecoder::load(&ProtoAsk {
            file: file.to_string_lossy().into_owned(),
            message: "shop.Nope".into()
        })
        .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
