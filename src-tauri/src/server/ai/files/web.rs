//! Pages from the web, got one at a time at the user's word: public sites only, slowly, and only
//! what a site lets programs read. Never the Mac itself, its network or the company's: an
//! address is looked up once, checked, and that very address is the one connected to; the same
//! again wherever a site sends on to.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

use super::Page;

/// What Conduit calls itself to a site: no word of who uses it.
const NAME: &str = "Conduit/1 (a personal reader; one page at a time)";
pub(super) const PAGE: usize = 10 * 1024 * 1024;
const HOPS: usize = 5;
/// The most pages of one site kept together, and the pause between two of them.
pub const MOST: usize = 50;
const PAUSE: Duration = Duration::from_millis(1000);
/// A section of a page this long is a page of its own to an answer.
const PART: usize = 4000;
/// Fewer letters than this, on a page with programs: they have yet to draw it.
const BARE: usize = 200;

/// A page as it came: kept, so what was read can be read again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Got {
    pub url: String,
    pub html: String,
    /// Its own program drew it: as it came, it said next to nothing.
    #[serde(default)]
    pub drawn: bool,
}

/// Whether an address is on the public internet.
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !(v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_broadcast()
                || v.is_multicast()
                || v.is_unspecified()
                || v.is_documentation()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(v) => {
            let s = v.segments();
            // one that carries an IPv4 address is judged by it
            if let Some(four) = v.to_ipv4_mapped() {
                return public(IpAddr::V4(four));
            }
            let within = |hi: u16, lo: u16| public(IpAddr::V4(std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)));
            match s[0] {
                0x2002 => within(s[1], s[2]),
                0x0064 if s[1] == 0xff9b => s[2] == 0 && within(s[6], s[7]),
                // 2000::/3 is all that is given out; of it, Teredo and documentation are not sites
                0x2001 if s[1] == 0 || s[1] == 0xdb8 => false,
                a => (a & 0xe000) == 0x2000,
            }
        }
    }
}

/// An address the user typed, as one Conduit may get.
pub fn address(typed: &str) -> Result<Url, String> {
    let typed = typed.trim();
    let whole = if typed.contains("://") { typed.to_string() } else { format!("https://{typed}") };
    let mut u = Url::parse(&whole).map_err(|_| "this is not a web address".to_string())?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err("only http and https pages can be added".into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("the address holds a user name or password: leave it out".into());
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err("this is not a web address".into());
    }
    u.set_fragment(None);
    Ok(u)
}

pub(super) async fn place(u: &Url) -> Result<Vec<SocketAddr>, String> {
    let host = u.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']').to_string();
    let port = u.port_or_known_default().unwrap_or(443);
    let all: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port)).await.map_err(|_| format!("{host} was not found"))?.collect();
    // only its public addresses are ever connected to (some sites list a broken private one too)
    let nets = nets();
    let all: Vec<SocketAddr> = all.into_iter().filter(|a| allowed(a.ip()) && (here() || !nets.iter().any(|n| within(a.ip(), *n)))).collect();
    if all.is_empty() {
        return Err(format!("{host} is on this Mac or a private network: Conduit adds pages of public sites only"));
    }
    Ok(all)
}

/// The end-to-end tests serve their pages on this Mac: the development server alone, told so when
/// it starts, takes loopback for a site.
fn allowed(ip: IpAddr) -> bool {
    public(ip) || (ip.is_loopback() && here())
}

/// The networks this Mac is in, each by its address here and its mask. With IPv6 the Mac and all
/// else at home may have addresses that look like any site's.
fn nets() -> Vec<(IpAddr, IpAddr)> {
    let mut out = vec![];
    // SAFETY: the list getifaddrs makes is read while it is there, and given back once; an
    // address is read as what its family says it is
    unsafe {
        let mut all = std::ptr::null_mut();
        if libc::getifaddrs(&mut all) != 0 {
            return out;
        }
        let ip = |a: *const libc::sockaddr, family: i32| match family {
            libc::AF_INET => Some(IpAddr::from((*a.cast::<libc::sockaddr_in>()).sin_addr.s_addr.to_ne_bytes())),
            libc::AF_INET6 => Some(IpAddr::from((*a.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr)),
            _ => None,
        };
        let mut next = all;
        while let Some(one) = next.as_ref() {
            next = one.ifa_next;
            if one.ifa_addr.is_null() || one.ifa_netmask.is_null() {
                continue;
            }
            // a mask does not always say its own family
            let family = i32::from((*one.ifa_addr).sa_family);
            if let (Some(at), Some(mask)) = (ip(one.ifa_addr, family), ip(one.ifa_netmask, family)) {
                out.push((at, mask));
            }
        }
        libc::freeifaddrs(all);
    }
    out
}

fn within(ip: IpAddr, (at, mask): (IpAddr, IpAddr)) -> bool {
    let same = |a: &[u8], b: &[u8], m: &[u8]| a.iter().zip(b).zip(m).all(|((a, b), m)| a & m == b & m);
    match (ip, at, mask) {
        (IpAddr::V4(a), IpAddr::V4(b), IpAddr::V4(m)) => a == b || (m.octets()[0] == 255 && same(&a.octets(), &b.octets(), &m.octets())),
        (IpAddr::V6(a), IpAddr::V6(b), IpAddr::V6(m)) => a == b || (m.octets()[..4] == [255; 4] && same(&a.octets(), &b.octets(), &m.octets())),
        _ => false,
    }
}

pub(super) fn here() -> bool {
    cfg!(feature = "devserve") && std::env::var_os("CONDUIT_TEST_WEB").is_some()
}

/// What lies at the bottom of an error: "error sending request" helps nobody.
fn cause(e: &dyn std::error::Error) -> String {
    e.source().map_or_else(|| e.to_string(), cause)
}

/// One address got, following where it sends on to: where it ended, what kind it is, its bytes.
pub(super) async fn get(from: &Url) -> Result<(Url, String, Vec<u8>), String> {
    use futures_util::StreamExt;
    let mut u = from.clone();
    for _ in 0..=HOPS {
        let host = u.host_str().unwrap_or_default().to_string();
        let at = place(&u).await?;
        let http = reqwest::Client::builder()
            .user_agent(NAME)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve_to_addrs(&host, &at)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(40))
            .build()
            .map_err(|e| e.to_string())?;
        let r = http.get(u.clone()).header("accept", "text/html,application/xhtml+xml,application/pdf;q=0.9,*/*;q=0.5").send().await.map_err(|e| format!("{host} did not answer ({})", cause(&e.without_url())))?;
        if r.status().is_redirection() {
            let to = r.headers().get("location").and_then(|l| l.to_str().ok()).ok_or_else(|| format!("{host} sends on to nowhere"))?;
            u = address(u.join(to).map_err(|_| format!("{host} sends on to no web address"))?.as_str())?;
            continue;
        }
        if !r.status().is_success() {
            return Err(format!("{host} answered {}", r.status()));
        }
        let kind = r.headers().get("content-type").and_then(|t| t.to_str().ok()).unwrap_or("text/html").to_lowercase();
        let (mut out, mut body) = (vec![], r.bytes_stream());
        while let Some(b) = body.next().await {
            out.extend_from_slice(&b.map_err(|e| format!("the page did not arrive whole ({})", e.without_url()))?);
            if out.len() > PAGE {
                return Err(format!("the page is over {} MB", PAGE / 1024 / 1024));
            }
        }
        return Ok((u, kind, out));
    }
    Err("the address sends on from one page to the next without end".into())
}

/// Whether a site's `robots.txt` lets every program read `path`: the longest rule that fits
/// decides, `Allow` before `Disallow` when two are as long (RFC 9309).
fn may(robots: &str, path: &str) -> bool {
    let (mut ours, mut naming) = (false, false);
    let mut best: (usize, bool) = (0, true);
    for l in robots.lines() {
        let l = l.split('#').next().unwrap_or_default();
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        match k.trim().to_lowercase().as_str() {
            "user-agent" => {
                if !naming {
                    ours = false;
                }
                naming = true;
                ours |= v == "*" || v.eq_ignore_ascii_case("conduit");
            }
            k @ ("allow" | "disallow") => {
                naming = false;
                if ours && !v.is_empty() && fits(v, path) && (v.len() > best.0 || (v.len() == best.0 && k == "allow")) {
                    best = (v.len(), k == "allow");
                }
            }
            _ => {}
        }
    }
    best.1
}

fn fits(rule: &str, path: &str) -> bool {
    let (rule, end) = rule.strip_suffix('$').map_or((rule, false), |r| (r, true));
    let mut parts = rule.split('*');
    let Some(mut rest) = path.strip_prefix(parts.next().unwrap_or_default()) else { return false };
    let mut open = false;
    for p in parts {
        open = p.is_empty();
        let Some(i) = rest.find(p) else { return false };
        rest = &rest[i + p.len()..];
    }
    !end || open || rest.is_empty()
}

fn path(u: &Url) -> String {
    u.query().map_or_else(|| u.path().to_string(), |q| format!("{}?{q}", u.path()))
}

/// What is not among the pages that came.
#[derive(Default)]
pub struct Missed {
    /// some did not come this time, and what they lead to is not known
    pub some: bool,
    /// these are not there any more
    pub gone: Vec<String>,
}

/// What came from an address: pages of a site, or a file it turned out to be.
pub enum Came {
    Pages(Vec<Got>, Missed),
    File { name: String, bytes: Vec<u8> },
}

/// The page at `typed`; with `most` over 1, the pages under it that it links to as well.
pub async fn bring(typed: &str, most: usize) -> Result<Came, String> {
    let start = address(typed)?;
    let rules = |u: &Url| u.join("/robots.txt").map_err(|e| e.to_string());
    // none there, or none that can be read: a site says nothing against it
    let robots = match get(&rules(&start)?).await {
        Ok((_, _, b)) => String::from_utf8_lossy(&b).to_string(),
        Err(_) => String::new(),
    };
    let no = "this site asks programs not to read this page: open it in your browser, and add it as a saved file if you need it";
    if !may(&robots, &path(&start)) {
        return Err(no.into());
    }
    let (first, kind, bytes) = get(&start).await?;
    // sent on to another site: that one's rules hold
    let robots = match first.origin() == start.origin() {
        true => robots,
        false => get(&rules(&first)?).await.map(|r| String::from_utf8_lossy(&r.2).to_string()).unwrap_or_default(),
    };
    if !may(&robots, &path(&first)) {
        return Err(no.into());
    }
    if !kind.contains("html") {
        let ending = [("pdf", "pdf"), ("json", "json"), ("csv", "csv"), ("png", "png"), ("jpeg", "jpg"), ("text/", "txt")].iter().find(|(k, _)| kind.contains(k)).map(|x| x.1);
        let ending = ending.ok_or_else(|| format!("this address is no page but a {}: download it and add the file", kind.split(';').next().unwrap_or("file")))?;
        let last = first.path_segments().and_then(|mut s| s.next_back().map(str::to_string)).filter(|s| !s.is_empty()).unwrap_or_else(|| first.host_str().unwrap_or("file").to_string());
        let last = percent_encoding::percent_decode_str(&last).decode_utf8_lossy().to_string();
        let name = if last.to_lowercase().ends_with(&format!(".{ending}")) { last } else { format!("{last}.{ending}") };
        return Ok(Came::File { name, bytes });
    }
    let page = Got { url: first.to_string(), html: words(&bytes, &kind), drawn: false };
    let mut out = vec![drawn(page, &first, &robots).await];
    // under the page's own folder: `/docs/start` brings `/docs/…`, never the whole site
    let folder = first.path().rsplit_once('/').map_or("/", |x| x.0).to_string() + "/";
    let mut seen: Vec<String> = vec![start.to_string(), first.to_string()];
    let mut next: VecDeque<Url> = links(&out[0].html, &first).into();
    // what does not come, or is no page, counts too: a list of files is not got one by one
    let mut missed = Missed::default();
    let (began, most) = (std::time::Instant::now(), most.min(MOST));
    while out.len() < most && seen.len() < 2 + most * 2 && began.elapsed().as_secs() < 300 {
        let Some(u) = next.pop_front() else { break };
        if seen.contains(&u.to_string()) || u.origin() != first.origin() || !u.path().starts_with(&folder) || !may(&robots, &path(&u)) {
            continue;
        }
        seen.push(u.to_string());
        tokio::time::sleep(PAUSE).await;
        // one that does not come leaves the rest
        let (at, kind, bytes) = match get(&u).await {
            Ok(came) => came,
            Err(e) if e.contains("answered 404") || e.contains("answered 410") => {
                missed.gone.push(u.to_string());
                continue;
            }
            Err(_) => {
                missed.some = true;
                continue;
            }
        };
        if at.origin() != first.origin() || !kind.contains("html") || out.iter().any(|g| g.url == at.as_str()) {
            continue;
        }
        let html = words(&bytes, &kind);
        let page = drawn(Got { url: at.to_string(), html, drawn: false }, &at, &robots).await;
        next.extend(links(&page.html, &at));
        out.push(page);
    }
    // out of time, with others still in line
    missed.some |= began.elapsed().as_secs() >= 300 && !next.is_empty();
    Ok(Came::Pages(out, missed))
}

/// Whether a page as it came says next to nothing itself: a program in the browser is to draw it.
fn bare(g: &Got) -> bool {
    let doc = dom_query::Document::from(g.html.as_str());
    if doc.select("script").is_empty() {
        return false;
    }
    doc.select("script, style, noscript, svg, template").remove();
    doc.select("body").text().chars().filter(|c| c.is_alphanumeric()).count() < BARE
}

/// The page as its program draws it, where that says more; else as it came.
async fn drawn(g: Got, at: &Url, robots: &str) -> Got {
    if !bare(&g) {
        return g;
    }
    let said = |g: &Got| everything(g).chars().filter(|c| c.is_alphanumeric()).count();
    match super::draw::page(at).await {
        // sent on by its program: only within the site, to what programs may read
        Ok(new) if said(&new) > said(&g) && Url::parse(&new.url).is_ok_and(|u| u.origin() == at.origin() && may(robots, &path(&u))) => new,
        Ok(_) => g,
        Err(e) => {
            eprintln!("draw: {} was read as it came: {e}", at.host_str().unwrap_or_default());
            g
        }
    }
}

/// A page's bytes as text, in the alphabet it says it is in.
fn words(bytes: &[u8], kind: &str) -> String {
    let named = |s: &str| {
        let at = s.find("charset=")? + 8;
        let name: String = s[at..].trim_start_matches(['"', '\'']).chars().take_while(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).collect();
        encoding_rs::Encoding::for_label(name.as_bytes())
    };
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).to_lowercase();
    let by = named(kind).or_else(|| named(&head)).unwrap_or(encoding_rs::UTF_8);
    by.decode(bytes).0.to_string()
}

fn links(html: &str, at: &Url) -> Vec<Url> {
    let doc = dom_query::Document::from(html);
    let base = doc.select("base[href]").attr("href").and_then(|b| at.join(&b).ok()).unwrap_or_else(|| at.clone());
    let found = doc.select("a[href]");
    found.iter().filter_map(|a| address(base.join(&a.attr("href")?).ok()?.as_str()).ok()).collect()
}

/// What a page is about: its title, and its main text without menus and advertisements.
pub fn read(g: &Got) -> (String, String) {
    main_text(g, 30)
}

/// The same for one who looks for something on it: with all beside the menus when the main text
/// may not be the whole of it.
pub fn most(g: &Got) -> (String, String) {
    main_text(g, 60)
}

/// The part taken for the article, if it is at least so many hundredths of the page.
fn main_text(g: &Got, share: usize) -> (String, String) {
    let how = dom_smoothie::Config { text_mode: dom_smoothie::TextMode::Markdown, ..Default::default() };
    let whole = || {
        let doc = dom_query::Document::from(g.html.as_str());
        doc.select("head > :not(title), script, style, noscript, nav, header, footer, svg").remove();
        let title = doc.select("title").text().trim().to_string();
        doc.select("title").remove();
        (title, doc.md(None).to_string())
    };
    match dom_smoothie::Readability::new(g.html.as_str(), Some(g.url.as_str()).filter(|u| !u.is_empty()), Some(how)).and_then(|mut r| r.parse()) {
        // a page of short pieces (a list, a table of prices) is taken for one with no article
        Ok(a) if a.text_content.trim().chars().count() > 200 => {
            let main = a.text_content.trim().to_string();
            let (_, all) = whole();
            // it took a small part for the article (a long disclaimer, say): then the page as it is
            let small = main.chars().count() * 100 < all.chars().count() * share;
            (a.title.trim().to_string(), if small { all } else { main })
        }
        _ => whole(),
    }
}

/// All the words on a page, its menus and small print too: where a quote is looked for.
pub fn everything(g: &Got) -> String {
    let doc = dom_query::Document::from(g.html.as_str());
    doc.select("script, style, noscript, svg").remove();
    format!("{}\n{}", doc.select("title").text(), doc.select("body").text())
}

/// A heading's words, when a line is one: without its marks and the address it links to.
fn heading(l: &str) -> Option<String> {
    let rest = l.trim_start_matches('#');
    let marks = l.len() - rest.len();
    if !(1..=6).contains(&marks) || !rest.starts_with(' ') {
        return None;
    }
    let (mut out, mut in_address) = (String::new(), false);
    let mut before = ' ';
    for c in rest.trim().chars() {
        match c {
            '(' if before == ']' => in_address = true,
            ')' if in_address => in_address = false,
            '[' | ']' | '`' | '*' => {}
            c if !in_address => out.push(c),
            _ => {}
        }
        before = c;
    }
    let out = out.replace('\\', "").trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// Kept pages as the parts an answer points to: each page, a long one cut at its headings.
pub fn pages(kept: &[u8]) -> Result<Vec<Page>, String> {
    let all: Vec<Got> = serde_json::from_slice(kept).map_err(|_| "the kept page is damaged: get it again".to_string())?;
    let mut out = vec![];
    for g in &all {
        let (title, text) = read(g);
        let label = if all.len() == 1 { String::new() } else if title.is_empty() { g.url.clone() } else { title };
        // each part with its first heading; a line in a piece of code is none
        let (mut part, mut parts) = ((None, String::new()), vec![]);
        let mut code = false;
        for l in text.lines() {
            code ^= l.trim_start().starts_with("```");
            let head = if code { None } else { heading(l) };
            if (head.is_some() && part.1.len() > PART / 4) || part.1.len() + l.len() > PART * 2 {
                parts.push(std::mem::take(&mut part));
            }
            if part.0.is_none() {
                part.0 = head;
            }
            part.1.push_str(l);
            part.1.push('\n');
        }
        parts.push(part);
        for (i, (head, p)) in parts.into_iter().enumerate().filter(|(_, p)| !p.1.trim().is_empty()) {
            let head = head.map(|h| super::super::panel::clip(&h, 60));
            let within = head.unwrap_or_else(|| format!("part {}", i + 1));
            let label = if label.is_empty() { within } else if i == 0 { label.clone() } else { format!("{label}: {within}") };
            out.push(Page { label, text: p, seen: false });
        }
    }
    if out.is_empty() {
        return Err("the page has no text of its own: it may be drawn by a program in the browser. Save it as a PDF there and add that".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_are_sites() {
        for ip in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "64:ff9b::a00:1", "2002:7f00:1::", "2001:0:1::1", "::127.0.0.1"] {
            assert!(!public(ip.parse().unwrap()), "{ip} is no public site");
        }
        for ip in ["1.1.1.1", "142.250.4.100", "2606:4700::1111"] {
            assert!(public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn what_shares_a_network_with_this_mac_is_no_site() {
        let net = |a: &str, m: &str| (a.parse().unwrap(), m.parse().unwrap());
        let home = net("2405:3800:1:2::5", "ffff:ffff:ffff:ffff::");
        for (ip, is) in [("2405:3800:1:2::5", true), ("2405:3800:1:2:aa::9", true), ("2405:3800:1:3::5", false), ("1.1.1.1", false)] {
            assert_eq!(within(ip.parse().unwrap(), home), is, "{ip}");
        }
        // a VPN that takes everything makes no site a neighbour
        assert!(!within("1.1.1.1".parse().unwrap(), net("8.8.8.8", "0.0.0.0")));
        assert!(nets().iter().any(|(at, _)| at.is_loopback()), "the networks of this Mac are read");
    }

    #[test]
    fn an_address_is_a_web_page_and_holds_no_password() {
        assert_eq!(address("example.com/a#part").unwrap().as_str(), "https://example.com/a");
        for no in ["file:///etc/passwd", "ftp://example.com", "https://me:pw@example.com", "javascript://x", ""] {
            assert!(address(no).is_err(), "{no}");
        }
    }

    #[tokio::test]
    async fn a_name_for_this_mac_is_refused_before_anything_is_sent() {
        for u in ["http://localhost:7788/", "http://127.0.0.1/", "http://[::1]/", "http://2130706433/", "http://0x7f.1/"] {
            let e = get(&address(u).unwrap()).await.unwrap_err();
            assert!(e.contains("private network"), "{u}: {e}");
        }
    }

    #[test]
    fn a_sites_own_rules_are_kept() {
        let r = "User-agent: other\nDisallow: /\n\nUser-agent: *\nDisallow: /private\nAllow: /private/open\nDisallow: /*.zip$\nDisallow:\n";
        assert!(may(r, "/a") && may(r, "/private/open/x") && may(r, "/a.zip?x"));
        assert!(!may(r, "/private/x") && !may(r, "/files/a.zip"));
        assert!(may("", "/") && !may("User-agent: *\nDisallow: /", "/"));
    }

    #[test]
    fn a_heading_is_its_words() {
        assert_eq!(heading("### [The `String` Type](#the-string-type)").as_deref(), Some("The String Type"));
        assert_eq!(heading("## Price (2026)").as_deref(), Some("Price (2026)"));
        assert_eq!((heading("#![allow(unused)]"), heading("#hashtag"), heading("text")), (None, None, None));
    }

    #[test]
    fn a_page_is_read_without_its_menus_in_the_alphabet_it_is_in() {
        let body = "这是正文的一段，讲价钱和时间，长到像一篇文章。".repeat(12);
        let html = format!("<html><head><title>价钱</title></head><body><nav>首页 登入 购物车</nav><article><h1>价钱</h1><p>{body}</p><h2>运费</h2><p>{body}</p></article></body></html>");
        let kept = serde_json::to_vec(&[Got { url: "https://example.com/".into(), html: html.clone(), drawn: false }]).unwrap();
        let text: String = pages(&kept).unwrap().into_iter().map(|p| p.text).collect();
        assert!(text.contains("讲价钱和时间") && !text.contains("购物车"), "{text}");
        let (gbk, _, _) = encoding_rs::GBK.encode("价钱");
        assert_eq!(words(&gbk, "text/html; charset=gbk"), "价钱");
    }
}
