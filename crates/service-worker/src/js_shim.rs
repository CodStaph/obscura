//! Loader for the Service Worker global-scope shim (js_shim.js).

/// The SW global-scope shim source. The host runtime (obscura-js) evaluates
/// this in a fresh realm with `self` bound to a ServiceWorkerGlobalScope;
/// the shim leaves `globalThis.__obscuraSwInstalled` set for the lifecycle
/// walk to observe.
pub fn eval_shim() -> &'static str {
    include_str!("../js_shim.js")
}
