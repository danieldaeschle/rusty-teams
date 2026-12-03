// Personal Teams Free page-fetch on teams.live.com (ADR 0027).
// Acquires a SkypeToken via consumer authz inside the page (never returned to Rust),
// then calls chatsvc/CSA with X-Skypetoken. Cookies alone are not enough.
try {
  const cache = (window.__rustyTeamsPersonalSkype = window.__rustyTeamsPersonalSkype || {});
  const now = Date.now();
  if (!cache.token || !cache.expires || cache.expires <= now + 60000) {
    let bearer = null;
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      let entry;
      try {
        entry = JSON.parse(localStorage.getItem(key));
      } catch (error) {
        continue;
      }
      if (
        !entry ||
        entry.credentialType !== "AccessToken" ||
        (entry.tokenType && entry.tokenType !== "Bearer") ||
        typeof entry.secret !== "string" ||
        !entry.secret ||
        Number(entry.expiresOn) * 1000 <= now
      ) {
        continue;
      }
      if (!/auth\.fl\.teams\.microsoft\.com/i.test(entry.target || "")) {
        continue;
      }
      bearer = entry.secret;
      break;
    }
    if (!bearer) {
      return { status: 0, body: "no auth.fl.teams access token on the personal page" };
    }
    let authz;
    try {
      authz = await fetch("https://teams.live.com/api/auth/v2.0/authz/consumer", {
        method: "POST",
        credentials: "include",
        headers: {
          Authorization: "Bearer " + bearer,
          "Content-Type": "application/json",
          "x-ms-client-type": "desktop",
          "x-ms-client-version": "27/24010100000",
        },
        body: "{}",
      });
    } catch (error) {
      return { status: 0, body: "authz_unreachable: " + String(error) };
    }
    if (!authz.ok) {
      return { status: authz.status, body: "authz_http_" + authz.status };
    }
    let answer;
    try {
      answer = await authz.json();
    } catch (error) {
      return { status: 0, body: "authz_shape" };
    }
    const skype = answer && answer.skypeToken && answer.skypeToken.skypetoken;
    if (typeof skype !== "string" || !skype) {
      return { status: 0, body: "authz_no_skypetoken" };
    }
    cache.token = skype;
    cache.expires = now + Number((answer.skypeToken && answer.skypeToken.expiresIn) || 3600) * 1000;
  }

  const headers = {
    ...(args.headers || {}),
    "X-Skypetoken": cache.token,
  };
  // JSON posts need Content-Type; skype_fetch_args does not always set it, and
  // middle-tier searchUsers answers 415 without it.
  if (
    args.body !== null &&
    args.body !== undefined &&
    !Object.keys(headers).some((name) => /^content-type$/i.test(name))
  ) {
    headers["Content-Type"] = "application/json";
  }
  // Middle-tier (/api/mt/…) needs the mtsvc MSAL access token from page storage.
  if (/\/api\/mt\//i.test(args.url || "")) {
    let mtBearer = null;
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      let entry;
      try {
        entry = JSON.parse(localStorage.getItem(key));
      } catch (error) {
        continue;
      }
      if (
        !entry ||
        entry.credentialType !== "AccessToken" ||
        typeof entry.secret !== "string" ||
        !entry.secret ||
        Number(entry.expiresOn) * 1000 <= now
      ) {
        continue;
      }
      if (!/mtsvc\.fl\.teams\.microsoft\.com/i.test(entry.target || "")) {
        continue;
      }
      mtBearer = entry.secret;
      break;
    }
    if (!mtBearer) {
      return { status: 0, body: "no mtsvc.fl.teams access token on the personal page" };
    }
    headers.Authorization = "Bearer " + mtBearer;
  }
  const init = {
    method: args.method,
    credentials: "include",
    headers,
  };
  if (args.body !== null && args.body !== undefined) {
    init.body = typeof args.body === "string" ? args.body : JSON.stringify(args.body);
  }
  const response = await fetch(args.url, init);
  const text = await response.text();
  let body = text;
  try {
    body = text ? JSON.parse(text) : null;
  } catch (error) {}
  return {
    status: response.status,
    retryAfter: response.headers.get("Retry-After"),
    body,
  };
} catch (error) {
  return { status: 0, body: String(error) };
}
