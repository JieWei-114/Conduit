//! A page that a program draws in the browser, drawn here as a browser would: by macOS's own
//! WebKit, in a process of its own that ends with the page (`conduit draw`). Nothing is shown,
//! played or kept. A page's program must not reach this Mac or its network: all it asks for goes
//! through a proxy of Conduit's, which holds it to public sites as `web.rs` does. WebKit takes
//! what is on this Mac past any proxy, so a rule of its own keeps it from that.

use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use url::Url;

use super::web::{place, Got, PAGE};

/// How this program is started to draw a page.
pub const DRAW: &str = "draw";
/// The longest a page may take to stand still.
const TIME: Duration = Duration::from_secs(15);
/// The most a page and all it asks for may bring.
const MOST: usize = 60 * 1024 * 1024;
/// The most connections of a page at once: each takes two of the few files a program may open.
const AT_ONCE: usize = 48;
/// Each takes the memory of a browser's tab.
static ROOM: Semaphore = Semaphore::const_new(2);

#[derive(Serialize, Deserialize)]
struct Order {
    url: String,
    proxy: u16,
    /// the end-to-end tests' pages are on this Mac
    here: bool,
}

#[derive(Serialize, Deserialize)]
struct Drawn {
    url: String,
    html: String,
    error: String,
}

/// The page at an address, once its programs have drawn it.
pub async fn page(url: &Url) -> Result<Got, String> {
    let _room = ROOM.acquire().await.map_err(|e| e.to_string())?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
    let order = Order { url: url.to_string(), proxy: listener.local_addr().map_err(|e| e.to_string())?.port(), here: super::web::here() };
    let gate = Ended(tokio::spawn(proxy(listener)));
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = tokio::process::Command::new(program)
        .arg(DRAW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("the page could not be drawn: {e}"))?;
    let (Some(mut to), Some(mut from)) = (child.stdin.take(), child.stdout.take().map(|o| o.take(MOST as u64))) else { return Err("the page could not be drawn".into()) };
    to.write_all(serde_json::json!(order).to_string().as_bytes()).await.map_err(|e| e.to_string())?;
    drop(to);
    let mut said = vec![];
    let whole = from.read_to_end(&mut said);
    tokio::time::timeout(TIME + Duration::from_secs(5), whole).await.map_err(|_| "the page took too long to draw")?.map_err(|e| e.to_string())?;
    drop(gate);
    let drawn: Drawn = serde_json::from_slice(&said).map_err(|_| "the page could not be drawn")?;
    if !drawn.error.is_empty() {
        return Err(drawn.error);
    }
    Ok(Got { url: drawn.url, html: drawn.html, drawn: true })
}

/// Ends the proxy, and what still goes through it, with the page.
struct Ended(tokio::task::JoinHandle<()>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn proxy(listener: TcpListener) {
    let left = Arc::new(AtomicUsize::new(MOST));
    let mut all = tokio::task::JoinSet::new();
    loop {
        while all.try_join_next().is_some() {}
        if all.len() >= AT_ONCE {
            all.join_next().await;
        }
        match listener.accept().await {
            Ok((from, _)) => drop(all.spawn(pass(from, left.clone()))),
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// One connection of the page's, led to where it asks if that is a public site.
async fn pass(from: TcpStream, left: Arc<AtomicUsize>) -> Option<()> {
    let mut from = BufReader::new(from);
    let mut first = String::new();
    (&mut from).take(4096).read_line(&mut first).await.ok()?;
    loop {
        let mut line = String::new();
        let n = (&mut from).take(8192).read_line(&mut line).await.ok()?;
        if n == 0 || line.trim().is_empty() {
            break;
        }
    }
    let mut words = first.split_whitespace();
    let asked = (words.next() == Some("CONNECT")).then(|| words.next()).flatten();
    let to = match asked.and_then(|a| Url::parse(&format!("https://{a}/")).ok()) {
        Some(u) => tokio::time::timeout(Duration::from_secs(10), place(&u)).await.ok()?.ok(),
        None => None,
    };
    let Some(to) = to else {
        from.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n").await.ok()?;
        return None;
    };
    let to = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(&to[..])).await.ok()?.ok()?;
    from.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.ok()?;
    let (mut back, mut out) = to.into_split();
    let (mut asks, mut gets) = tokio::io::split(from);
    let bring = async {
        let mut some = vec![0; 32 * 1024];
        while let Ok(n @ 1..) = back.read(&mut some).await {
            let enough = left.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |l| l.checked_sub(n)).is_err();
            if enough || gets.write_all(&some[..n]).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        () = bring => {}
        // the page has said all it had to say, and may still wait for the answer
        () = async { let _ = tokio::io::copy(&mut asks, &mut out).await; std::future::pending::<()>().await } => {}
    }
    Some(())
}

/// What the process that draws does: an order in, the page out.
pub fn run() -> i32 {
    let mut asked = String::new();
    let _ = std::io::stdin().take(64 * 1024).read_to_string(&mut asked);
    let drawn = match serde_json::from_str::<Order>(&asked) {
        Ok(order) => draw(&order),
        Err(_) => Err("nothing to draw".into()),
    };
    let drawn = drawn.unwrap_or_else(|error| Drawn { url: String::new(), html: String::new(), error });
    let done = std::io::stdout().write_all(serde_json::json!(drawn).to_string().as_bytes());
    i32::from(done.is_err())
}

#[cfg(not(target_os = "macos"))]
fn draw(_: &Order) -> Result<Drawn, String> {
    Err("pages drawn by a program are read on a Mac only".into())
}

#[cfg(target_os = "macos")]
use mac::draw;

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::{Cell, RefCell};
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::rc::Rc;
    use std::time::Instant;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSArray, NSDate, NSDefaultRunLoopMode, NSError, NSHTTPURLResponse, NSRunLoop, NSString, NSURLRequest, NSURL};
    use objc2_web_kit::{
        WKAudiovisualMediaTypes, WKContentRuleList, WKContentRuleListStore, WKInactiveSchedulingPolicy, WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse, WKNavigationResponsePolicy, WKUserScript, WKUserScriptInjectionTime, WKWebView,
        WKWebViewConfiguration, WKWebsiteDataStore,
    };

    use super::{Drawn, Order, PAGE, TIME};

    /// Pages draw nothing while hidden, and WebRTC would go past the proxy. What a page still
    /// waits for is counted: one that says little may only be loading.
    const BEFORE: &str = "Object.defineProperty(document, 'hidden', { get: () => false });
Object.defineProperty(document, 'visibilityState', { get: () => 'visible' });
window.requestAnimationFrame = (f) => setTimeout(() => f(performance.now()), 16);
window.cancelAnimationFrame = clearTimeout;
let waits = 0;
const { fetch: get } = window, { send } = XMLHttpRequest.prototype;
window.fetch = (...a) => { waits++; return get(...a).finally(() => waits--); };
XMLHttpRequest.prototype.send = function (...a) { waits++; this.addEventListener('loadend', () => waits--, { once: true }); return send.apply(this, a); };
Object.defineProperty(window, '__waits', { get: () => waits });
for (const n of ['RTCPeerConnection', 'webkitRTCPeerConnection', 'RTCDataChannel']) { try { delete window[n]; Object.defineProperty(window, n, { value: undefined }); } catch {} }";
    /// How much is there, to see whether more still comes.
    const SIZE: &str = "document.readyState === 'loading' || !document.body ? '' : String(document.body.innerText.length) + ' ' + document.querySelectorAll('*').length + ' ' + (window.__waits || 0)";
    /// The page as it stands, with what is inside its components.
    const WHOLE: &str = "(() => { const put = (from, to) => { const a = from.querySelectorAll('*'), b = to.querySelectorAll('*');
a.forEach((e, i) => { if (!e.shadowRoot || !b[i]) return; const d = document.createElement('div');
for (const n of e.shadowRoot.childNodes) d.appendChild(n.cloneNode(true)); put(e.shadowRoot, d); inside.push([b[i], d]); }); };
const inside = []; const copy = document.documentElement.cloneNode(true); put(document.documentElement, copy); for (const [e, d] of inside) e.prepend(d);
return '<!doctype html>' + copy.outerHTML; })()";

    /// Hosts WebKit asks without the proxy: this Mac by name, and every bare number, as no page
    /// needs one. A name that only leads here goes to the proxy, which looks. And no film or
    /// sound: another part of macOS gets those.
    const NEVER: &str = r#"[
{"trigger":{"url-filter":"^[a-z]+://([^/]*@)?([^/:@]*\\.)?localhost\\.?[:/]"},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://([^/]*@)?[0-9.]+[:/]"},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://([^/]*@)?\\["},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://([^/]*@)?[^/:@.]+[:/]"},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://([^/]*@)?[^/:@]*\\.local\\.?[:/]"},"action":{"type":"block"}},
{"trigger":{"url-filter":".*","resource-type":["media"]},"action":{"type":"block"}}
]"#;

    #[derive(Default)]
    struct State {
        /// The site it is of: the page itself stays there.
        host: RefCell<String>,
        came: Cell<bool>,
        failed: RefCell<Option<String>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = State]
        struct Watcher;

        unsafe impl NSObjectProtocol for Watcher {}

        unsafe impl WKNavigationDelegate for Watcher {
            /// Only what a page shows: never another program on this Mac by way of its own kind of address.
            #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
            fn decide(&self, _: &WKWebView, action: &WKNavigationAction, answer: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>) {
                let kind = unsafe { action.request() }.URL().and_then(|u| u.scheme()).map(|s| s.to_string().to_lowercase());
                let mut page = kind.is_some_and(|k| matches!(k.as_str(), "http" | "https" | "about" | "blob" | "data"));
                // sent elsewhere it would not be taken, and macOS may open an app for the address
                if unsafe { action.targetFrame() }.is_none_or(|f| unsafe { f.isMainFrame() }) {
                    let host = unsafe { action.request() }.URL().and_then(|u| u.host()).map(|h| h.to_string());
                    page &= host.is_some_and(|h| h.eq_ignore_ascii_case(&self.ivars().host.borrow()));
                }
                answer.call((if page { WKNavigationActionPolicy::Allow } else { WKNavigationActionPolicy::Cancel },));
            }

            /// What answers instead of the page (a refusal, a check for people) is not the page.
            #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
            fn answered(&self, _: &WKWebView, came: &WKNavigationResponse, answer: &block2::DynBlock<dyn Fn(WKNavigationResponsePolicy)>) {
                let response = unsafe { came.response() };
                let status = response.downcast_ref::<NSHTTPURLResponse>().map_or(200, |r| r.statusCode());
                let html = response.MIMEType().is_some_and(|m| m.to_string().contains("html"));
                let main = unsafe { came.isForMainFrame() };
                let good = html && (200..300).contains(&status);
                if main && !good {
                    *self.ivars().failed.borrow_mut() = Some(format!("the site answered {status} when the page was drawn"));
                }
                answer.call((if good { WKNavigationResponsePolicy::Allow } else { WKNavigationResponsePolicy::Cancel },));
            }

            #[unsafe(method(webView:didFinishNavigation:))]
            fn finished(&self, _: &WKWebView, _: Option<&WKNavigation>) {
                self.ivars().came.set(true);
            }

            #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
            fn failed(&self, _: &WKWebView, _: Option<&WKNavigation>, e: &NSError) {
                // one that takes the place of another, or was refused above, leaves the page there
                if !self.ivars().came.get() && !matches!(e.code(), -999 | 102) {
                    *self.ivars().failed.borrow_mut() = Some(format!("the page could not be drawn: {}", e.localizedDescription()));
                }
            }

            #[unsafe(method(webViewWebContentProcessDidTerminate:))]
            fn ended(&self, _: &WKWebView) {
                *self.ivars().failed.borrow_mut() = Some("the page broke while it was drawn".into());
            }
        }
    );

    /// Has all a page asks for go through the proxy. Found when run: macOS 13 has no such thing.
    fn lead(store: &WKWebsiteDataStore, port: u16) -> Result<(), String> {
        type Endpoint = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut AnyObject;
        type Proxy = unsafe extern "C" fn(*mut AnyObject, *mut AnyObject) -> *mut AnyObject;
        let old = || "pages drawn by a program need macOS 14 or newer".to_string();
        let can: bool = unsafe { msg_send![store, respondsToSelector: sel!(setProxyConfigurations:)] };
        // SAFETY: system functions with these signatures (Network/proxy_config.h); each gives an object we own
        let proxy = unsafe {
            let network = libc::dlopen(c"/System/Library/Frameworks/Network.framework/Network".as_ptr(), libc::RTLD_LAZY);
            let find = |name: &CStr| Some(libc::dlsym(network, name.as_ptr())).filter(|f: &*mut c_void| !f.is_null());
            if network.is_null() || !can {
                return Err(old());
            }
            let endpoint: Endpoint = std::mem::transmute(find(c"nw_endpoint_create_host").ok_or_else(old)?);
            let config: Proxy = std::mem::transmute(find(c"nw_proxy_config_create_http_connect").ok_or_else(old)?);
            let port = CString::new(port.to_string()).map_err(|e| e.to_string())?;
            let endpoint = Retained::from_raw(endpoint(c"127.0.0.1".as_ptr(), port.as_ptr())).ok_or_else(old)?;
            Retained::from_raw(config(Retained::as_ptr(&endpoint).cast_mut(), std::ptr::null_mut())).ok_or_else(old)?
        };
        let all = NSArray::from_retained_slice(&[proxy]);
        let _: () = unsafe { msg_send![store, setProxyConfigurations: &*all] };
        Ok(())
    }

    /// The rule against this Mac, made ready; without it nothing is drawn.
    fn rule(main: MainThreadMarker, until: Instant) -> Result<Retained<WKContentRuleList>, String> {
        let folder = std::env::temp_dir().join(format!("conduit-draw-{}", std::process::id()));
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let made: Rc<RefCell<Option<Option<Retained<WKContentRuleList>>>>> = Rc::default();
        let to = made.clone();
        let done = RcBlock::new(move |list: *mut WKContentRuleList, _: *mut NSError| {
            // SAFETY: WebKit gives the list, or none
            *to.borrow_mut() = Some(unsafe { Retained::retain(list) });
        });
        unsafe {
            let at = NSURL::fileURLWithPath(&NSString::from_str(&folder.to_string_lossy()));
            let store = WKContentRuleListStore::storeWithURL(Some(&at), main).ok_or("the page could not be drawn")?;
            store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(Some(&NSString::from_str("never")), Some(&NSString::from_str(NEVER)), Some(&done));
        }
        while made.borrow().is_none() && Instant::now() < until {
            moment(0.02);
        }
        let _ = std::fs::remove_dir_all(&folder);
        made.take().flatten().ok_or_else(|| "the page could not be drawn: no rule to hold it".into())
    }

    /// A moment in which WebKit does its work.
    fn moment(seconds: f64) {
        let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
        let began = Instant::now();
        // SAFETY: a constant of the system
        while began.elapsed().as_secs_f64() < seconds && NSRunLoop::currentRunLoop().runMode_beforeDate(unsafe { NSDefaultRunLoopMode }, &until) {}
    }

    /// What a script on the page gives back.
    fn ask(view: &WKWebView, script: &str, until: Instant) -> Option<String> {
        let said: Rc<RefCell<Option<Option<String>>>> = Rc::default();
        let to = said.clone();
        let done = RcBlock::new(move |value: *mut AnyObject, _: *mut NSError| {
            // SAFETY: WebKit gives an object that lives through this call, or none
            let text = unsafe { value.as_ref() }.and_then(|v| v.downcast_ref::<NSString>()).map(ToString::to_string);
            *to.borrow_mut() = Some(text);
        });
        unsafe { view.evaluateJavaScript_completionHandler(&NSString::from_str(script), Some(&done)) };
        while said.borrow().is_none() && Instant::now() < until {
            moment(0.02);
        }
        said.take().flatten()
    }

    pub fn draw(order: &Order) -> Result<Drawn, String> {
        let main = MainThreadMarker::new().ok_or("not on the main thread")?;
        // no place in the Dock, and nothing of it is ever in front
        NSApplication::sharedApplication(main).setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let until = Instant::now() + TIME;
        let url = NSURL::URLWithString(&NSString::from_str(&order.url)).ok_or("this is not a web address")?;
        let host = url.host().map(|h| h.to_string()).unwrap_or_default();
        let (view, watcher) = unsafe {
            let config = WKWebViewConfiguration::new(main);
            let store = WKWebsiteDataStore::nonPersistentDataStore(main);
            lead(&store, order.proxy)?;
            config.setWebsiteDataStore(&store);
            config.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::All);
            config.setApplicationNameForUserAgent(Some(&NSString::from_str("Conduit/1")));
            config.preferences().setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
            let before = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(WKUserScript::alloc(main), &NSString::from_str(BEFORE), WKUserScriptInjectionTime::AtDocumentStart, false);
            config.userContentController().addUserScript(&before);
            if !order.here {
                config.userContentController().addContentRuleList(&*rule(main, until)?);
            }
            // tall: some pages bring only what would be seen
            let size = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(1280.0, 3000.0));
            let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(main), size, &config);
            let watcher: Retained<Watcher> = msg_send![super(Watcher::alloc(main).set_ivars(State { host: RefCell::new(host), ..State::default() })), init];
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*watcher)));
            view.loadRequest(&NSURLRequest::requestWithURL(&url));
            (view, watcher)
        };
        let (mut last, mut still) = (String::new(), 0);
        // the same for a second, or two where it says little: then it is taken for whole
        while Instant::now() < until && still < 10 {
            moment(0.2);
            if let Some(why) = watcher.ivars().failed.take() {
                return Err(why);
            }
            let now = ask(&view, SIZE, until).unwrap_or_default();
            let words: usize = now.split(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0);
            let waits = words <= 200 && !now.ends_with(" 0");
            let step = watcher.ivars().came.get() && !now.is_empty() && now == last && !waits;
            still = if step { still + if words > 200 { 2 } else { 1 } } else { 0 };
            last = now;
        }
        let html = ask(&view, WHOLE, until + std::time::Duration::from_secs(2)).filter(|h| !h.is_empty()).ok_or("the page took too long to draw")?;
        if html.len() > PAGE {
            return Err(format!("the page is over {} MB once drawn", PAGE / 1024 / 1024));
        }
        let at = unsafe { view.URL() }.and_then(|u| u.absoluteString()).map_or_else(|| order.url.clone(), |u| u.to_string());
        Ok(Drawn { url: at, html, error: String::new() })
    }
}
