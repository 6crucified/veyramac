// SPDX-License-Identifier: GPL-3.0-only
//! Sony sign-in page in a web view window. Credentials are typed into Sony's
//! page; Pixel never sees them. The web view uses a non-persistent data
//! store, so no Sony cookies stay behind.
//!
//! * Account ID (Remote Play pairing): watch for the redirect to
//!   remoteplay.dl.playstation.net and exchange its code for the account id.
//! * Presence (game detection): same sign-in, then read the session's npsso
//!   token from ssocookie, which is traded for PlayStation App tokens.

use std::cell::{Cell, RefCell};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, Message, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSError, NSString, NSURL, NSURLRequest};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKWebView, WKWebViewConfiguration,
    WKWebsiteDataStore,
};
use pixel_input::psn;

use crate::model::SignInKind;

pub type Done = Box<dyn Fn(Result<String, String>)>;

pub struct State {
    kind: SignInKind,
    done: Cell<bool>,
    reading_sso: Cell<bool>,
    on_done: Done,
    window: RefCell<Option<Retained<NSWindow>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PixelSignInDelegate"]
    #[ivars = State]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(&self, web: &WKWebView, action: &WKNavigationAction, handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>) {
            let url = unsafe { action.request() }.URL().and_then(|u| u.absoluteString()).map(|s| s.to_string());
            let cancel = self.check(web, url.as_deref());
            handler.call((if cancel { WKNavigationActionPolicy::Cancel } else { WKNavigationActionPolicy::Allow },));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed(&self, web: &WKWebView, _nav: Option<&WKNavigation>, error: &NSError) {
            if self.check(web, current(web).as_deref()) || error.code() == -999 {
                return;
            }
            eprintln!("[pixel] sign-in page failed: {}", error.localizedDescription());
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, web: &WKWebView, _nav: Option<&WKNavigation>) {
            let s = self.ivars();
            let url = current(web).unwrap_or_default();
            if s.reading_sso.get() && !s.done.get() && url.starts_with(psn::SSO_COOKIE_URL) {
                let me: Retained<Delegate> = self.retain();
                let block = RcBlock::new(move |body: *mut AnyObject, _err: *mut NSError| {
                    let text = unsafe { body.as_ref() }
                        .and_then(|b| b.downcast_ref::<NSString>())
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    let npsso = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|j| j["npsso"].as_str().map(String::from));
                    match npsso.filter(|n| !n.is_empty()) {
                        Some(n) => me.finish(Ok(n)),
                        None => me.finish(Err("Signed in, but Sony gave no session token. Try again.".into())),
                    }
                });
                unsafe { web.evaluateJavaScript_completionHandler(&NSString::from_str("document.body.innerText"), Some(&block)) };
                return;
            }
            self.check(web, Some(&url));
        }
    }
);

fn current(web: &WKWebView) -> Option<String> {
    unsafe { web.URL() }.and_then(|u| u.absoluteString()).map(|s| s.to_string())
}

impl Delegate {
    fn finish(&self, r: Result<String, String>) {
        let s = self.ivars();
        if s.done.replace(true) {
            return;
        }
        if let Some(w) = s.window.borrow_mut().take() {
            w.close();
        }
        (s.on_done)(r);
    }

    /// Every path WebKit may report the redirect through ends here. True when
    /// the navigation should stop.
    fn check(&self, web: &WKWebView, url: Option<&str>) -> bool {
        let Some(url) = url else { return false };
        let is_redirect = url::Url::parse(url).ok().and_then(|u| u.host_str().map(String::from)).as_deref() == Some(psn::account::REDIRECT_HOST);
        if !is_redirect {
            return false;
        }
        let s = self.ivars();
        match s.kind {
            SignInKind::Presence => {
                // Signed in: fetch the SSO token in this same session (its cookies).
                if !s.done.get() && !s.reading_sso.replace(true) {
                    let req = NSURLRequest::requestWithURL(&NSURL::URLWithString(&NSString::from_str(psn::SSO_COOKIE_URL)).unwrap());
                    unsafe { web.loadRequest(&req) };
                }
            }
            SignInKind::AccountId => {
                if s.done.get() {
                    return true;
                }
                match psn::account::code_from_redirect(url) {
                    Some(code) => {
                        s.done.set(true);
                        if let Some(w) = s.window.borrow_mut().take() {
                            w.close();
                        }
                        // Exchange off the main thread.
                        let (tx, rx) = std::sync::mpsc::channel();
                        std::thread::spawn(move || {
                            let _ = tx.send(psn::account::account_id(&code));
                        });
                        let r = rx.recv().unwrap_or(Err("sign-in failed".into()));
                        (s.on_done)(r);
                    }
                    None => {
                        let err = url::Url::parse(url)
                            .ok()
                            .and_then(|u| u.query_pairs().find(|(k, _)| k == "error_description" || k == "error").map(|(_, v)| v.into_owned()));
                        self.finish(Err(format!("Sony returned no code{}", err.map(|e| format!(": {e}")).unwrap_or(".".into()))));
                    }
                }
            }
        }
        true
    }
}

thread_local! {
    static OPEN: RefCell<Vec<(Retained<Delegate>, Retained<WKWebView>)>> = const { RefCell::new(Vec::new()) };
}

/// Opens Sony's sign-in in its own window. `on_done` runs on the main thread.
pub fn open_sign_in(kind: SignInKind, on_done: Done) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let url = psn::account::login_url();
    let frame = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(560.0, 720.0));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Sign in with PlayStation"));
    let cfg = unsafe { WKWebViewConfiguration::new(mtm) };
    unsafe { cfg.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm)) };
    let web = unsafe { WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &cfg) };
    // Some sign-in pages refuse unknown embedded browsers; present as Safari.
    unsafe {
        web.setCustomUserAgent(Some(&NSString::from_str(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15",
        )))
    };
    let delegate = Delegate::alloc(mtm).set_ivars(State {
        kind,
        done: Cell::new(false),
        reading_sso: Cell::new(false),
        on_done,
        window: RefCell::new(Some(window.clone())),
    });
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    unsafe { web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
    window.setContentView(Some(&web));
    window.center();
    window.makeKeyAndOrderFront(None);
    let req = NSURLRequest::requestWithURL(&NSURL::URLWithString(&NSString::from_str(&url)).unwrap());
    unsafe { web.loadRequest(&req) };
    OPEN.with(|o| o.borrow_mut().push((delegate, web)));
}
