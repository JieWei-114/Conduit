//! Undoing a `Content-Encoding`, shared by the HTTP panel's responses and the webhook receiver's
//! captured bodies: gzip (`x-gzip`), deflate (zlib-wrapped, or raw as some servers send it), br
//! and zstd. Every layer's output is capped, so a small compressed body that expands to gigabytes
//! (a zip bomb) stops at the cap instead of filling memory.

use std::io::Read;

/// The codings this module undoes, as an error names them.
const KNOWN: &str = "gzip, deflate, br, zstd";

/// What decoding a body came to.
#[derive(Debug, PartialEq)]
pub struct Decoded {
    /// The decoded bytes, at most the cap asked for.
    pub bytes: Vec<u8>,
    /// The decoded body is longer than the cap: only its first bytes are here.
    pub cut: bool,
    /// Decoding stopped part way (a body cut short on the wire, or corrupt): `bytes` holds what
    /// decoded before that.
    pub error: Option<String>,
}

/// The codings named by a `Content-Encoding` value, in the order they were applied, without
/// `identity`; `None` when there is nothing to undo.
pub fn codings(header: &str) -> Option<Vec<String>> {
    let list: Vec<String> = header
        .split(',')
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty() && c != "identity")
        .collect();
    (!list.is_empty()).then_some(list)
}

/// `input` with every coding in `header` undone, last applied first, each layer's output capped
/// at `max_out` bytes. `Err` only when nothing could be decoded at all: a coding this module does
/// not know (the message says which and what it reads), or a body that is not in the coding it
/// claims. A body that breaks off part way keeps what decoded, with the reason in `error`.
pub fn decode(header: &str, input: &[u8], max_out: usize) -> Result<Decoded, String> {
    // no body at all (HEAD, 204, 304, `Content-Length: 0`) has nothing to undo, whatever the
    // header claims: a server that compresses everything still sends these empty
    let Some(list) = codings(header).filter(|_| !input.is_empty()) else {
        return Ok(Decoded {
            bytes: input.to_vec(),
            cut: false,
            error: None,
        });
    };
    if let Some(unknown) = list.iter().find(|c| !is_known(c)) {
        return Err(format!(
            "content-encoding {unknown:?} is not one Conduit decodes ({KNOWN}): shown as received"
        ));
    }
    let mut data = input.to_vec();
    let mut cut = false;
    let mut error = None;
    for coding in list.iter().rev() {
        let layer = decode_one(coding, &data, max_out);
        // a layer below a cut one reads only the first part of its input, so it ends early by
        // design: that is the cap, said by `cut`, not an error. One that gives nothing at all for
        // another reason is not in the coding it claims, cut or not
        if cut {
            if layer.bytes.is_empty() {
                if let Some(why) = layer.error.filter(|why| why != ENDS_EARLY) {
                    return Err(format!("could not decode {coding}: {why}"));
                }
            }
            data = layer.bytes;
            continue;
        }
        if layer.bytes.is_empty() {
            if let Some(why) = layer.error {
                // nothing came out of this layer: the body is not what its header says
                return Err(format!("could not decode {coding}: {why}"));
            }
        }
        cut |= layer.cut;
        if error.is_none() {
            error = layer
                .error
                .map(|why| format!("{coding} stopped part way: {why}"));
        }
        data = layer.bytes;
    }
    Ok(Decoded {
        bytes: data,
        cut,
        error,
    })
}

fn is_known(coding: &str) -> bool {
    matches!(coding, "gzip" | "x-gzip" | "deflate" | "br" | "zstd")
}

fn decode_one(coding: &str, input: &[u8], max_out: usize) -> Decoded {
    match coding {
        // several gzip members one after another are one body (what `cat a.gz b.gz` makes)
        "gzip" | "x-gzip" => read_capped(flate2::read::MultiGzDecoder::new(input), max_out),
        // HTTP's deflate is zlib-wrapped, but some servers send raw deflate: the two-byte zlib
        // header (method 8, a check that divides by 31) tells them apart
        "deflate" if is_zlib(input) => read_capped(flate2::read::ZlibDecoder::new(input), max_out),
        "deflate" => read_capped(flate2::read::DeflateDecoder::new(input), max_out),
        "br" => read_capped(
            brotli_decompressor::Decompressor::new(input, 64 * 1024),
            max_out,
        ),
        "zstd" => match zstd::stream::read::Decoder::new(input) {
            Ok(mut d) => {
                // RFC 9659: an HTTP zstd body's window is at most 8 MB, so a frame asking for
                // more (and as much memory) is refused rather than allocated
                if let Err(e) = d.window_log_max(23) {
                    return failed(e);
                }
                read_capped(d, max_out)
            }
            Err(e) => failed(e),
        },
        _ => unreachable!("checked by is_known"),
    }
}

fn failed(e: std::io::Error) -> Decoded {
    Decoded {
        bytes: Vec::new(),
        cut: false,
        error: Some(e.to_string()),
    }
}

/// Why a layer stopped when its input ran out part way.
const ENDS_EARLY: &str = "the compressed body ends early";

fn is_zlib(b: &[u8]) -> bool {
    b.len() >= 2 && b[0] & 0x0f == 8 && (u16::from(b[0]) << 8 | u16::from(b[1])) % 31 == 0
}

/// Everything `r` gives up to `max_out` bytes; one byte past it marks the output cut.
fn read_capped(mut r: impl Read, max_out: usize) -> Decoded {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match r.read(&mut buf) {
            Ok(0) => {
                return Decoded {
                    bytes: out,
                    cut: false,
                    error: None,
                }
            }
            Ok(n) => {
                let room = max_out - out.len();
                if n > room {
                    out.extend_from_slice(&buf[..room]);
                    return Decoded {
                        bytes: out,
                        cut: true,
                        error: None,
                    };
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let why = if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    ENDS_EARLY.to_string()
                } else {
                    e.to_string()
                };
                return Decoded {
                    bytes: out,
                    cut: false,
                    error: Some(why),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gzip(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn zlib(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn raw_deflate(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn br(b: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            w.write_all(b).unwrap();
        }
        out
    }

    const TEXT: &[u8] = b"{\"gzipped\": true, \"words\": \"the same words again and again\"}";

    #[test]
    fn every_coding_is_undone() {
        for (coding, body) in [
            ("gzip", gzip(TEXT)),
            ("x-gzip", gzip(TEXT)),
            ("deflate", zlib(TEXT)),
            ("deflate", raw_deflate(TEXT)),
            ("br", br(TEXT)),
            ("zstd", zstd::encode_all(TEXT, 3).unwrap()),
            ("identity", TEXT.to_vec()),
            ("", TEXT.to_vec()),
        ] {
            let d = decode(coding, &body, 1 << 20).unwrap();
            assert_eq!(d.bytes, TEXT, "{coding}");
            assert!(!d.cut && d.error.is_none(), "{coding}: {d:?}");
        }
    }

    #[test]
    fn several_codings_are_undone_last_first() {
        // applied gzip, then br: br is undone first
        let body = br(&gzip(TEXT));
        let d = decode("gzip, br", &body, 1 << 20).unwrap();
        assert_eq!(d.bytes, TEXT);
        assert_eq!(
            codings("Identity, GZIP ,br"),
            Some(vec!["gzip".into(), "br".into()])
        );
        assert_eq!(codings(" identity "), None);
    }

    #[test]
    fn a_zip_bomb_stops_at_the_cap() {
        // 64 MB of zeros compress to about 64 KB; the cap keeps memory to 1 MB
        let zeros = vec![0u8; 64 << 20];
        for (coding, body) in [
            ("gzip", gzip(&zeros)),
            ("zstd", zstd::encode_all(&zeros[..], 3).unwrap()),
            ("br", br(&zeros)),
        ] {
            let d = decode(coding, &body, 1 << 20).unwrap();
            assert_eq!(d.bytes.len(), 1 << 20, "{coding}");
            assert!(d.cut, "{coding}");
        }
    }

    #[test]
    fn a_body_cut_on_the_wire_keeps_what_decoded() {
        let long: Vec<u8> = (0..200_000u32).flat_map(|i| i.to_le_bytes()).collect();
        let whole = gzip(&long);
        let d = decode("gzip", &whole[..whole.len() / 2], 1 << 22).unwrap();
        assert!(
            !d.bytes.is_empty() && d.bytes.len() < long.len(),
            "{}",
            d.bytes.len()
        );
        assert_eq!(&long[..d.bytes.len()], &d.bytes[..], "a true prefix");
        assert!(d.error.unwrap().contains("ends early"));
    }

    #[test]
    fn an_empty_body_decodes_to_nothing_without_an_error() {
        // HEAD, 204 and `Content-Length: 0` from a server that compresses everything
        for coding in ["gzip", "deflate", "br", "zstd", "gzip, br", "compress"] {
            let d = decode(coding, b"", 1 << 20).unwrap();
            assert_eq!(
                d,
                Decoded {
                    bytes: Vec::new(),
                    cut: false,
                    error: None
                },
                "{coding}"
            );
        }
    }

    #[test]
    fn a_layer_cut_at_the_cap_is_a_cut_not_an_error_below_it() {
        // gzip inside br: br's output stops at the cap, so the gzip under it ends early
        let long: Vec<u8> = (0..400_000u32).flat_map(|i| i.to_le_bytes()).collect();
        let body = br(&gzip(&long));
        let d = decode("gzip, br", &body, 64 * 1024).unwrap();
        assert!(d.cut, "{:?}", d.error);
        assert_eq!(d.error, None);
        assert_eq!(&long[..d.bytes.len()], &d.bytes[..], "a true prefix");
        // what is inside the cut layer is not gzip at all: said, not shown as a cut body
        let junk: Vec<u8> = (0..400_000u32)
            .flat_map(|i| (i * 7919).to_le_bytes())
            .collect();
        let e = decode("gzip, br", &br(&junk), 64 * 1024).unwrap_err();
        assert!(e.starts_with("could not decode gzip"), "{e}");
    }

    #[test]
    fn an_unknown_or_wrong_coding_says_why() {
        let e = decode("compress", b"abc", 100).unwrap_err();
        assert!(
            e.contains("\"compress\"") && e.contains("gzip, deflate, br, zstd"),
            "{e}"
        );
        let e = decode("gzip", b"not gzip at all", 100).unwrap_err();
        assert!(e.starts_with("could not decode gzip"), "{e}");
    }
}
