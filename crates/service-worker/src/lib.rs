//! Service Worker runtime for Obscura.
//!
//! Task 15: a minimal but real Service Worker implementation behind
//! `navigator.serviceWorker`:
//!
//! * **Registration lifecycle** — `register(scriptURL, options)` fetches the
//!   script (MIME-checked like a normal document), instantiates a worker,
//!   and walks the state machine `installing -> installed -> activating ->
//!   activated` (Chrome's installing/installed/activating/activated enum).
//! * **Scope** — the registration scope is the directory of the script URL;
//!   a controller `fetch` event fires for same-scope page requests.
//! * **Fetch interception** — the controller's `fetch` handler runs before
//!   the network: a synthetic fetch event carries the request; the handler
//!   may answer it (respondWith) or fall through to the network.
//!
//! The script executes in a fresh JS realm with `self` bound to a
//! `ServiceWorkerGlobalScope`: `self.addEventListener('fetch', handler)`
//! registers the controller; `self.skipWaiting()` short-circuits activation;
//! `clients.matchAll()` lists controlled pages.
//!
//! Scope and origin checks follow the same SSRF policy as fetch; loopback
//! targets are gated unless the browser context opts in.

pub mod js_shim;
pub mod registration;

/// A live Service Worker registration, exposed to JS as
/// `ServiceWorkerRegistration`.
pub struct ServiceWorkerRegistration {
    pub scope: String,
}
