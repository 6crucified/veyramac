// SPDX-License-Identifier: GPL-3.0-only
// Sony sign-in page in a web view, used only to read the PSN account ID.
// Credentials are typed into Sony's page; Pixel never sees them. The web view
// uses a non-persistent data store, so no Sony cookies stay behind.
import os
import SwiftUI
import PixelInput
import WebKit

private let log = Logger(subsystem: "app.pixel.mac", category: "psn-login")

/// Which Sony sign-in: the Remote Play one (account ID for pairing) or the
/// PlayStation App one (PSN presence, for game detection).
enum LoginKind {
    case accountID, presence
    /// Both start on the Remote Play sign-in page (Sony's page for the
    /// PlayStation App client fails inside a web view). For presence, once
    /// signed in the view reads the session's npsso token, which is then
    /// traded for PlayStation App tokens without any page.
    var url: URL { self == .accountID ? PSNAccountLookup.loginURL : PSNAccountLookup.loginURLv3 }
    func isRedirect(_ u: URL) -> Bool { u.host == PSNAccountLookup.redirectHost }
    func code(_ u: URL) -> String? { PSNAccountLookup.code(fromRedirect: u) }
}

struct PSNLoginSheet: View {
    var kind: LoginKind = .accountID
    let onResult: (Result<String, Error>?) -> Void   // nil = cancelled
    @StateObject private var state = LoginState()

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Sign in with PlayStation").font(.headline)
                Text(state.host).font(.caption.monospaced()).foregroundStyle(.secondary).lineLimit(1)
                Spacer()
                if state.working { ProgressView().controlSize(.small) }
                Button("Cancel") { onResult(nil) }
            }
            .padding(12)
            Divider()
            SonyWebView(state: state, kind: kind) { code in finish(code: code) }
            Divider()
            VStack(alignment: .leading, spacing: 6) {
                if let e = state.error { Text(e).font(.caption).foregroundStyle(.orange) }
                Text(kind == .accountID
                     ? "You sign in on Sony's page. Pixel only reads your account ID from Sony's reply and keeps nothing else."
                     : "You sign in on Sony's page. Pixel keeps a sign-in token in your Keychain and only reads what your account is playing.")
                    .font(.caption).foregroundStyle(.secondary)
                if kind == .presence {
                    Text("Page won't load? Sign in at playstation.com in your browser, then open ca.account.sony.com/api/v1/ssocookie there and paste the npsso value here:")
                        .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    HStack {
                        SecureField("npsso (64 characters)", text: $state.manual).textFieldStyle(.roundedBorder).font(.caption)
                        Button("Open in browser") { NSWorkspace.shared.open(PSNPresence.ssoCookieURL) }
                        Button("Use") {
                            // Accept the bare value or the whole {"npsso":"…"} reply.
                            let raw = state.manual.trimmingCharacters(in: .whitespacesAndNewlines)
                            let json = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: Any]
                            finish(code: (json?["npsso"] as? String) ?? raw.trimmingCharacters(in: CharacterSet(charactersIn: "\"")))
                        }
                            .disabled(state.manual.count < 20)
                    }
                }
                if kind == .accountID { HStack {
                    TextField("Stuck? Paste the address of a page starting with https://remoteplay.dl.playstation.net/…", text: $state.manual)
                        .textFieldStyle(.roundedBorder).font(.caption)
                    Button("Use") {
                        if let u = URL(string: state.manual.trimmingCharacters(in: .whitespacesAndNewlines)),
                           let code = kind.code(u) { finish(code: code) }
                        else { state.error = "That address has no sign-in code in it." }
                    }.disabled(state.manual.isEmpty)
                } }
            }
            .padding(10)
        }
        .frame(width: 560, height: 720)
    }

    private func finish(code: String) {
        guard !state.working else { return }
        state.working = true
        state.error = nil
        log.info("PSN sign-in code received, exchanging")
        Task { @MainActor in
            do {
                switch kind {
                case .accountID: onResult(.success(try await PSNAccountLookup.accountID(code: code)))
                case .presence: try await PSNPresence.link(npsso: code); onResult(.success("linked"))   // `code` is the npsso here
                }
            }
            catch {
                log.error("PSN account lookup failed: \(error.localizedDescription, privacy: .public)")
                state.working = false
                state.error = error.localizedDescription
            }
        }
    }
}

final class LoginState: ObservableObject {
    @Published var working = false
    @Published var error: String?
    @Published var host = ""
    @Published var manual = ""
}

struct SonyWebView: NSViewRepresentable {
    let state: LoginState
    var kind: LoginKind = .accountID
    let onCode: (String) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(state: state, kind: kind, onCode: onCode) }

    func makeNSView(context: Context) -> WKWebView {
        let cfg = WKWebViewConfiguration()
        cfg.websiteDataStore = .nonPersistent()
        let v = WKWebView(frame: .zero, configuration: cfg)
        // Some sign-in pages refuse unknown embedded browsers; present as Safari.
        v.customUserAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15"
        v.navigationDelegate = context.coordinator
        v.uiDelegate = context.coordinator
        context.coordinator.webView = v
        v.load(URLRequest(url: kind.url))
        return v
    }

    func updateNSView(_ v: WKWebView, context: Context) {}

    final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate {
        let state: LoginState
        let kind: LoginKind
        let onCode: (String) -> Void
        var done = false
        var readingSSO = false
        weak var webView: WKWebView?
        init(state: LoginState, kind: LoginKind, onCode: @escaping (String) -> Void) { self.state = state; self.kind = kind; self.onCode = onCode }

        /// Every path WebKit may report the redirect through ends here.
        @discardableResult
        private func check(_ url: URL?) -> Bool {
            guard let url else { return false }
            DispatchQueue.main.async { self.state.host = url.host ?? "" }
            guard kind.isRedirect(url) else { return false }
            if kind == .presence {
                // Signed in: fetch the SSO token in this same session (its cookies).
                if !done && !readingSSO {
                    readingSSO = true
                    DispatchQueue.main.async { self.webView?.load(URLRequest(url: PSNPresence.ssoCookieURL)) }
                }
                return true
            }
            if !done, let code = kind.code(url) {
                done = true
                DispatchQueue.main.async { self.onCode(code) }
            } else if !done {
                let err = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "error_description" || $0.name == "error" }?.value
                DispatchQueue.main.async { self.state.error = "Sony returned no code" + (err.map { ": \($0)" } ?? ".") }
            }
            return true
        }

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                     decisionHandler: @escaping @MainActor (WKNavigationActionPolicy) -> Void) {
            decisionHandler(check(action.request.url) ? .cancel : .allow)
        }

        func webView(_ webView: WKWebView, didReceiveServerRedirectForProvisionalNavigation navigation: WKNavigation!) {
            if check(webView.url) { webView.stopLoading() }
        }

        func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
            let failing = (error as NSError).userInfo[NSURLErrorFailingURLErrorKey] as? URL
            if check(failing) || check(webView.url) { return }
            if (error as NSError).code == NSURLErrorCancelled { return }
            let host = failing?.host ?? webView.url?.host ?? "?"
            log.error("sign-in page failed: \(host, privacy: .public) \(error.localizedDescription, privacy: .public)")
            DispatchQueue.main.async { self.state.error = "Page failed to load (\(host)): \(error.localizedDescription)" }
        }

        func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) { check(webView.url) }
        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            if readingSSO, !done, webView.url?.path == PSNPresence.ssoCookieURL.path {
                webView.evaluateJavaScript("document.body.innerText") { [weak self] body, _ in
                    guard let self, !self.done else { return }
                    let json = (body as? String).flatMap { try? JSONSerialization.jsonObject(with: Data($0.utf8)) } as? [String: Any]
                    if let npsso = json?["npsso"] as? String, !npsso.isEmpty {
                        self.done = true
                        self.onCode(npsso)
                    } else {
                        self.state.error = "Signed in, but Sony gave no session token. Try again."
                    }
                }
                return
            }
            check(webView.url)
        }

        // Popups (window.open) load in the same view instead of being dropped.
        func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                     for action: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
            if !check(action.request.url) { webView.load(action.request) }
            return nil
        }
    }
}
