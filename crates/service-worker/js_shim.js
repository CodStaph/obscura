//! JS shim for the Service Worker global scope. This file is evaluated as
//! the SW script body with `self` bound to a `ServiceWorkerGlobalScope`.

/* global This */

(function () {
  'use strict';

  class ServiceWorkerGlobalScope {
    constructor() {
      this._controller = null;
      this._listeners = new Map();
      this._skipWaiting = false;
    }

    get registration() {
      return This._registration;
    }

    get clients() {
      return This._clients;
    }

    addEventListener(type, handler) {
      if (!this._listeners.has(type)) this._listeners.set(type, []);
      this._listeners.get(type).push(handler);
    }

    removeEventListener(type, handler) {
      const list = this._listeners.get(type);
      if (list) {
        const idx = list.indexOf(handler);
        if (idx >= 0) list.splice(idx, 1);
      }
    }

    async dispatchEvent(event) {
      const list = this._listeners.get(event.type) || [];
      for (const handler of list) {
        await handler(event);
      }
      return !event.defaultPrevented;
    }

    async fetch(request) {
      const event = new FetchEvent('fetch', { request });
      await this.dispatchEvent(event);
      if (event._responded) return event._response;
      return This._network(request);
    }

    skipWaiting() {
      this._skipWaiting = true;
    }

    claim() {
      // Claiming happens at activation; recorded for the lifecycle walk.
    }
  }

  class FetchEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this.request = init.request;
      this._response = null;
      this._responded = false;
    }

    respondWith(response) {
      this._response = response;
      this._responded = true;
    }
  }

  class ExtendableEvent extends Event {}

  class Clients {
    matchAll() {
      return Promise.resolve([]);
    }
  }

  const scope = new ServiceWorkerGlobalScope();
  This._registration = new ServiceWorkerRegistration(scope);
  This._clients = new Clients();
  This._network = (request) => fetch(request.url, { method: request.method });

  globalThis.self = scope;
  globalThis.ServiceWorkerGlobalScope = ServiceWorkerGlobalScope;
  globalThis.FetchEvent = FetchEvent;
  globalThis.ExtendableEvent = ExtendableEvent;
  globalThis.Clients = Clients;
  globalThis.ServiceWorkerRegistration = ServiceWorkerRegistration;

  // The script body runs as the SW install handler.
  globalThis.__obscuraSwInstalled = true;
})();
