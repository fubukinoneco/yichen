(() => {
  'use strict';
  const policy = __YICHEN_FINANCIAL_POLICY__;
  const NativeURL = URL;
  const decode = decodeURIComponent;
  const routeBlocked = (raw) => {
    let value = raw;
    for (let index = 0; index < 4; index += 1) {
      const next = decode(value);
      if (next === value) break;
      value = next;
    }
    return value.toLowerCase().split(/[\/\\?&;=#!]/).some((part) => {
      const point = part.lastIndexOf('.');
      if (point !== -1 && policy.route_file_extensions.includes(part.slice(point + 1))) {
        part = part.slice(0, point);
      }
      return policy.blocked_route_segments.includes(part);
    });
  };
  const localLiteral = (host) => {
    if (host.startsWith('[')) {
      return host === '[::1]' || /^\[f[cd][0-9a-f]{2}:/.test(host) || /^\[fe[89ab][0-9a-f]:/.test(host);
    }
    if (!/^\d+\.\d+\.\d+\.\d+$/.test(host)) return null;
    const [first, second] = host.split('.').map(Number);
    return first === 127 || first === 10 || (first === 172 && second >= 16 && second <= 31)
      || (first === 192 && second === 168) || (first === 169 && second === 254);
  };
  const allowed = (raw) => {
    try {
      if (!policy || policy.schema_version !== 1 || policy.deny_unclassified_nonlocal_ip !== true) return false;
      if (typeof raw !== 'string' || raw.length > 8192 || /[\x00-\x1f\x7f\\]/.test(raw)) return false;
      if (raw === 'about:blank') return true;
      const url = new NativeURL(raw, location.href);
      if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) return false;
      const host = url.hostname.toLowerCase().replace(/\.+$/, '');
      if (policy.blocked_domain_suffixes.some((domain) => host === domain || host.endsWith(`.${domain}`))) return false;
      if (host.split('.').some((label) => policy.blocked_host_labels.includes(label))) return false;
      if (localLiteral(host) === false) return false;
      if (routeBlocked(url.pathname) || routeBlocked(url.hash)) return false;
      for (const [key, value] of url.searchParams) {
        if (policy.route_query_keys.includes(key.toLowerCase()) && routeBlocked(value)) return false;
      }
      return true;
    } catch (_) {
      return false;
    }
  };
  Object.defineProperty(globalThis, '__yichen_nonfinancial_document_v1', {
    value: () => allowed(location.href), writable: false, configurable: false,
  });
  // Same-document routes do not always trigger native navigation/resource callbacks.
  for (const method of ['pushState', 'replaceState']) {
    const original = history[method].bind(history);
    history[method] = (state, unused, url) => {
      if (url != null && !allowed(new NativeURL(String(url), location.href).href)) {
        throw new Error('financial_destination_denied');
      }
      return original(state, unused, url);
    };
  }
  const stopDeniedDocument = () => {
    if (allowed(location.href)) return;
    window.stop();
    document.documentElement?.replaceChildren();
    location.replace('about:blank');
  };
  addEventListener('hashchange', stopDeniedDocument, true);
  addEventListener('popstate', stopDeniedDocument, true);
  stopDeniedDocument();
})();
