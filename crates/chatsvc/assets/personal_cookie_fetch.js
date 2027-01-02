// Personal Teams Free page-fetch on teams.live.com (ADR 0031).
// Acquires a SkypeToken via consumer authz inside the page (never returned to Rust),
// then calls chatsvc/CSA with X-Skypetoken (or AMS with skype_token). Cookies alone are not enough.
try {
  // Both attempts share the deadline. The authz request has its own timeout. Every request has
  // an end: the app does not navigate this page while a script runs in it.
  const signal = AbortSignal.timeout(args.timeoutMs || 180000);
  const cache = (window.__rustyTeamsPersonalSkype = window.__rustyTeamsPersonalSkype || {});
  const readTokenCache = __TOKEN_CACHE__;
  const unsealed = (window.__rustyTeamsUnsealed = window.__rustyTeamsUnsealed || new Map());
  let entries = [];
  const readEntries = async () => {
    entries = await readTokenCache(unsealed);
  };
  await readEntries();

  const activeHomeAccountId = () => {
    let activeHome = null;
    const homes = [];
    for (const [key, entry] of entries) {
      if (key.endsWith("active-account-filters") && entry.homeAccountId) {
        activeHome = entry.homeAccountId;
      }
      if (
        entry.credentialType === "AccessToken" &&
        entry.homeAccountId &&
        !homes.includes(entry.homeAccountId)
      ) {
        homes.push(entry.homeAccountId);
      }
    }
    if (activeHome) return { home: activeHome, ambiguous: false };
    if (homes.length > 1) return { home: null, ambiguous: true };
    return { home: homes.length === 1 ? homes[0] : null, ambiguous: false };
  };

  const findBearer = (pattern, now, identity, rejected) => {
    if (identity && identity.ambiguous) return null;
    const requiredHome = identity ? identity.home : null;
    let bearer = null;
    let bestExpires = 0;
    for (const [, entry] of entries) {
      if (
        entry.credentialType !== "AccessToken" ||
        (entry.tokenType && entry.tokenType !== "Bearer") ||
        typeof entry.secret !== "string" ||
        !entry.secret ||
        entry.secret === rejected
      ) {
        continue;
      }
      if (requiredHome && entry.homeAccountId !== requiredHome) {
        continue;
      }
      const expires = Number(entry.expiresOn) * 1000;
      if (!Number.isFinite(expires) || expires <= now || expires <= bestExpires) {
        continue;
      }
      if (!pattern.test(entry.target || "")) {
        continue;
      }
      bearer = entry.secret;
      bestExpires = expires;
    }
    return bearer;
  };

  const BEARER_SCOPES = {
    "auth.fl": "https://auth.fl.teams.microsoft.com/teams.auth.readwrite",
    "mtsvc.fl": "https://mtsvc.fl.teams.microsoft.com/teams.mt.readwrite",
    "personal.files": "https://my.microsoftpersonalcontent.com/v2/files.readwrite.all",
    "personal.graph": "https://graph.microsoft.com/files.readwrite",
  };

  const BEARER_PATTERNS = {
    "personal.files": /https:\/\/my\.microsoftpersonalcontent\.com\/v2\/files\.readwrite\.all/i,
    "personal.graph": /https:\/\/graph\.microsoft\.com\/files\.readwrite(?:\s|$)/i,
  };

  // Teams web renews a token only when it asks for something itself, which a hidden page may never
  // do. Then the page's own refresh token gets one, as MSAL would, kept in this page only.
  const renewBearer = async (service, identity) => {
    const now = Date.now();
    const refreshToken = entries
      .map(([, entry]) => entry)
      .filter(
        (entry) =>
          entry.credentialType === "RefreshToken" &&
          entry.homeAccountId === identity.home &&
          entry.secret &&
          (!entry.expiresOn || Number(entry.expiresOn) * 1000 > now),
      )
      .sort((first, second) => Number(second.lastUpdatedAt || 0) - Number(first.lastUpdatedAt || 0))[0];
    const tenant = (identity.home || "").split(".")[1];
    if (!refreshToken || !tenant) return null;
    const response = await fetch("https://login.microsoftonline.com/" + tenant + "/oauth2/v2.0/token", {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded;charset=UTF-8" },
      body: new URLSearchParams({
        client_id: refreshToken.clientId,
        grant_type: "refresh_token",
        refresh_token: refreshToken.secret,
        scope: BEARER_SCOPES[service] + " openid profile offline_access",
      }),
      signal: AbortSignal.timeout(20000),
    });
    if (!response.ok) return null;
    const answer = await response.json();
    return answer.access_token
      ? { token: answer.access_token, until: now + Number(answer.expires_in || 0) * 1000 }
      : null;
  };

  const bearerFor = async (service, identity, forceRefresh = false) => {
    const renewals = (cache.renewals = cache.renewals || {});
    const rejectedBearers = (cache.rejectedBearers = cache.rejectedBearers || {});
    const key = identity && identity.home ? service + "|" + identity.home : null;
    const rejected = key ? rejectedBearers[key] : null;
    const pattern =
      BEARER_PATTERNS[service] ||
      new RegExp(service.replace(".", "\\.") + "\\.teams\\.microsoft\\.com", "i");
    const stored = forceRefresh ? null : findBearer(pattern, Date.now(), identity, rejected);
    if (stored || !BEARER_SCOPES[service] || !identity || identity.ambiguous || !identity.home) {
      return stored;
    }
    const known = renewals[key];
    if (forceRefresh || !known || (!known.running && known.until <= Date.now() + 60000)) {
      const renewal = { running: true, token: null, until: 0 };
      renewals[key] = renewal;
      renewal.done = renewBearer(service, identity)
        .catch(() => null)
        .then((renewed) => {
          Object.assign(renewal, renewed || { until: Date.now() + 5 * 60000 }, { running: false });
        });
    }
    await renewals[key].done;
    return renewals[key].token;
  };

  // Requests run side by side; those without a token wait for the one that is fetching it.
  // Bind cached tokens to the active MSAL homeAccountId so an account switch never reuses
  // another account's SkypeToken or bearer.
  const currentIdentity = activeHomeAccountId();
  const acquireSkype = (forceRefresh) => {
    if (currentIdentity.ambiguous) {
      return { error: { status: 0, body: "ambiguous active account on the personal page" } };
    }
    if (
      !forceRefresh &&
      cache.token &&
      cache.homeAccountId === currentIdentity.home &&
      cache.expires &&
      cache.expires > Date.now() + 60000
    ) {
      return { token: cache.token, ams: cache.ams, fresh: false };
    }
    if (cache.homeAccountId !== currentIdentity.home) {
      cache.imageAuthExpires = 0;
    }
    if (!cache.acquiring || cache.acquiringHome !== currentIdentity.home) {
      const acquiringHome = currentIdentity.home;
      const acquiring = fetchSkype(currentIdentity);
      cache.acquiring = acquiring;
      cache.acquiringHome = acquiringHome;
      const done = () => {
        if (cache.acquiring === acquiring) {
          cache.acquiring = null;
          cache.acquiringHome = undefined;
        }
      };
      acquiring.then(done, done);
    }
    return cache.acquiring;
  };

  // Where the account's own presence service is, such as https://teams.live.com/ups/global. Only on
  // this origin: the requests to it carry the middle-tier bearer.
  const presenceBase = (address) => {
    try {
      const url = new URL(address, "https://teams.live.com/");
      const base = url.pathname.match(/^\/ups\/[a-z0-9-]+/i);
      return url.origin === "https://teams.live.com" && base ? url.origin + base[0] : null;
    } catch (error) {
      return null;
    }
  };

  const target = () => {
    const url = args.url || "";
    return cache.presence
      ? url.replace(/^https:\/\/teams\.live\.com\/ups\/[a-z0-9-]+(?=\/)/i, cache.presence)
      : url;
  };

  // With `BehaviorOverride: redirectAs404` the service names the right place of the account in the
  // Location of a 404. Teams web goes there and stays with it.
  const send = async (init) => {
    let response = await fetch(target(), init);
    for (let moves = 0; moves < 3 && response.status === 404; moves++) {
      const moved = /^https:\/\/teams\.live\.com\/ups\//i.test(args.url || "")
        ? presenceBase(response.headers.get("Location"))
        : null;
      if (!moved || moved === cache.presence) break;
      cache.presence = moved;
      if (response.body) await response.body.cancel();
      response = await fetch(target(), init);
    }
    return response;
  };

  const fetchSkype = async (identity) => {
    const now = Date.now();
    await readEntries();
    const bearer = await bearerFor("auth.fl", identity);
    if (!bearer) {
      return { error: { status: 0, body: "no auth.fl.teams access token on the personal page" } };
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
        signal: AbortSignal.timeout(20000),
      });
    } catch (error) {
      return { error: { status: 0, body: "authz_unreachable: " + String(error) } };
    }
    if (!authz.ok) {
      return { error: { status: authz.status, body: "authz_http_" + authz.status } };
    }
    let answer;
    try {
      answer = await authz.json();
    } catch (error) {
      return { error: { status: 0, body: "authz_shape" } };
    }
    const skype = answer && answer.skypeToken && answer.skypeToken.skypetoken;
    if (typeof skype !== "string" || !skype) {
      return { error: { status: 0, body: "authz_no_skypetoken" } };
    }
    const amsUrl = answer.regionGtms && answer.regionGtms.ams;
    const presence = presenceBase(answer.regionGtms && answer.regionGtms.presenceUPS);
    // Only publish into the shared cache if this identity is still active, so a late
    // overlapping acquisition from a previous account cannot clobber the active token.
    await readEntries();
    const latest = activeHomeAccountId();
    if (!latest.ambiguous && latest.home === identity.home) {
      cache.token = skype;
      cache.homeAccountId = identity.home;
      cache.ams = amsUrl;
      cache.presence = presence;
      cache.expires = now + Number((answer.skypeToken && answer.skypeToken.expiresIn) || 3600) * 1000;
    }
    return { token: skype, ams: amsUrl, fresh: true };
  };

  const ensureImageAuthCookie = async (skypeToken, forceRefresh) => {
    const now = Date.now();
    if (!forceRefresh && cache.imageAuthExpires && cache.imageAuthExpires > now + 60000) {
      return { ok: true };
    }
    const mtBearer = await bearerFor("mtsvc.fl", currentIdentity);
    if (!mtBearer) {
      return { error: { status: 0, body: "no mtsvc.fl.teams access token on the personal page" } };
    }
    try {
      const res = await fetch("https://teams.live.com/api/mt/beta/imageauth/cookie", {
        method: "POST",
        credentials: "include",
        headers: {
          Authorization: "Bearer " + mtBearer,
          "X-Skypetoken": skypeToken,
          "x-ms-client-type": "web",
        },
        signal,
      });
      if (!res.ok) {
        return { error: { status: res.status, body: "imageauth_http_" + res.status } };
      }
      cache.imageAuthExpires = now + 30 * 60 * 1000;
      return { ok: true };
    } catch (error) {
      return { error: { status: 0, body: "imageauth_unreachable: " + String(error) } };
    }
  };

  const buildInit = async (skypeToken) => {
    const headers = { ...(args.headers || {}) };
    if (args.authMode === "cookie") {
      return {
        init: {
          method: args.method || "GET",
          credentials: "include",
          headers,
        },
      };
    }
    if (args.authMode === "skype_token") {
      headers.Authorization = "skype_token " + skypeToken;
      if (!Object.keys(headers).some((name) => /^x-ms-client-version$/i.test(name))) {
        headers["x-ms-client-version"] = "1415/1.0.0.2018090100";
      }
      return { init: { method: args.method || "GET", headers } };
    }
    headers["X-Skypetoken"] = skypeToken;
    // Consumer chatsvc and CSA hide Skype-migrated chats unless both product context headers
    // are sent (proven live on teams.live.com/v2/).
    if (/\/api\/(?:csa|chatsvc)\//i.test(args.url || "")) {
      if (!Object.keys(headers).some((name) => /^ms-ic3-product$/i.test(name))) {
        headers["ms-ic3-product"] = "tfl";
      }
      if (!Object.keys(headers).some((name) => /^ms-ic3-additional-product$/i.test(name))) {
        headers["ms-ic3-additional-product"] = "Sfl";
      }
    }
    // JSON posts need Content-Type; skype_fetch_args does not always set it, and
    // middle-tier searchUsers answers 415 without it.
    if (
      args.body !== null &&
      args.body !== undefined &&
      !Object.keys(headers).some((name) => /^content-type$/i.test(name))
    ) {
      headers["Content-Type"] = "application/json";
    }
    // Middle-tier (/api/mt/…) and presence writes (/ups/…, #984) need the mtsvc MSAL access
    // token from page storage.
    // Restrict to the teams.live.com origin so a service-provided calling URL on
    // another host can never receive the middle-tier bearer.
    const sameOrigin = /^https:\/\/teams\.live\.com\//i.test(args.url || "");
    if (sameOrigin && /^https:\/\/teams\.live\.com\/(?:api\/mt|ups)\//i.test(args.url || "")) {
      const mtBearer = await bearerFor("mtsvc.fl", currentIdentity);
      if (!mtBearer) {
        return { error: { status: 0, body: "no mtsvc.fl.teams access token on the personal page" } };
      }
      headers.Authorization = "Bearer " + mtBearer;
    }
    const init = {
      method: args.method || "GET",
      credentials: sameOrigin ? "include" : "omit",
      headers,
    };
    if (args.body !== null && args.body !== undefined) {
      init.body = typeof args.body === "string" ? args.body : JSON.stringify(args.body);
    }
    return { init };
  };

  // Creates an AMS image readable by the conversation's members, then stores its bytes, as Teams
  // web does. The host comes from the account's own authz answer (regionGtms.ams).
  const uploadImage = async (skypeToken, amsHost) => {
    let ams;
    try {
      ams = new URL(amsHost);
    } catch (error) {
      return { status: 0, body: "authz_no_ams_host" };
    }
    if (ams.protocol !== "https:" || ams.port || !ams.hostname.endsWith(".asm.skype.com")) {
      return { status: 0, body: "authz_untrusted_ams_host" };
    }
    const objects = ams.origin + "/v1/objects/";
    const auth = {
      Authorization: "skype_token " + skypeToken,
      "x-ms-client-version": "1415/1.0.0.2018090100",
    };
    const refused = async (step, response) => ({
      status: response.status,
      retryAfter: response.headers.get("Retry-After"),
      body: step + "_" + (await response.text()).slice(0, 300),
    });
    const mode = args.upload.content === "original" && args.upload.create.sharingMode;
    const created = await fetch(objects, {
      method: "POST",
      headers: {
        ...auth,
        "Content-Type": "application/json",
        Accept: "application/json",
        ...(mode && { "x-ams-post-sharing-mode": mode }),
      },
      body: JSON.stringify(args.upload.create),
      signal,
    });
    if (!created.ok) return refused("create", created);
    const id = (await created.json()).id;
    const decoded = (base64) => Uint8Array.from(atob(base64), (character) => character.charCodeAt(0));
    const put = (content, headers, body) =>
      fetch(objects + encodeURIComponent(id) + "/content/" + content, {
        method: "PUT",
        headers: { ...auth, "Content-Type": "application/octet-stream", ...headers },
        body,
        signal,
      });
    for (const aside of args.upload.asides) {
      try {
        const headers = aside.language ? { "x-ams-meta-user-languages": aside.language } : {};
        await put(aside.content, headers, decoded(aside.base64));
      } catch (error) {
        // The message goes out without it, as in Teams.
        signal.throwIfAborted();
      }
    }
    const bytes = decoded(args.upload.base64);
    let status = 0;
    for (const [first, last] of args.upload.parts) {
      const range = {
        "Content-Range": `bytes ${first}-${last}/${bytes.length}`,
        ...(mode && { "X-AMS-Resumable-Upload-Supported": "true" }),
      };
      const stored = await put(args.upload.content, range, bytes.slice(first, last + 1));
      if (!stored.ok) return refused("put", stored);
      status = stored.status;
    }
    return { status, body: { id, base: ams.origin } };
  };

  const readResponse = async (response) => {
    if (args.binary && response.ok) {
      let blob;
      if (args.maxBytes) {
        const length = Number(response.headers.get("Content-Length"));
        if (Number.isFinite(length) && length > args.maxBytes) {
          if (response.body) await response.body.cancel();
          return { status: 413, body: "file exceeds " + args.maxBytes + " byte limit" };
        }
        if (response.body && typeof response.body.getReader === "function") {
          const reader = response.body.getReader();
          const chunks = [];
          let total = 0;
          while (true) {
            const { done, value } = await reader.read();
            if (done) break;
            total += value.byteLength;
            if (total > args.maxBytes) {
              await reader.cancel();
              return { status: 413, body: "file exceeds " + args.maxBytes + " byte limit" };
            }
            chunks.push(value);
          }
          blob = new Blob(chunks, { type: response.headers.get("Content-Type") || "" });
        } else {
          blob = await response.blob();
          if (blob.size > args.maxBytes) {
            return { status: 413, body: "file exceeds " + args.maxBytes + " byte limit" };
          }
        }
      } else {
        blob = await response.blob();
      }
      const base64 = await new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result).split(",")[1] || "");
        reader.onerror = () => reject(reader.error);
        reader.readAsDataURL(blob);
      });
      return {
        status: response.status,
        retryAfter: response.headers.get("Retry-After"),
        body: { base64, contentType: blob.type || response.headers.get("Content-Type") || "" },
      };
    }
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
  };

  const withBearer = async (service, sendWith) => {
    const bearer = await bearerFor(service, currentIdentity, false);
    if (!bearer) {
      return { status: 0, body: "no " + service + " access token on the personal page" };
    }
    let response = await sendWith(bearer);
    if (response.status === 401) {
      signal.throwIfAborted();
      if (currentIdentity && currentIdentity.home) {
        const rejectedBearers = (cache.rejectedBearers = cache.rejectedBearers || {});
        rejectedBearers[service + "|" + currentIdentity.home] = bearer;
      }
      const renewedBearer = await bearerFor(service, currentIdentity, true);
      if (renewedBearer && renewedBearer !== bearer) {
        if (response.body) await response.body.cancel();
        response = await sendWith(renewedBearer);
      }
    }
    return await readResponse(response);
  };

  const bodyOf = () => {
    if (typeof args.base64 === "string") {
      return Uint8Array.from(atob(args.base64), (character) => character.charCodeAt(0));
    }
    return args.body ? JSON.stringify(args.body) : undefined;
  };

  // The user's own OneDrive, for files sent in a chat.
  if (args.authMode === "personal_graph") {
    const url = args.url || "";
    if (!/^https:\/\/graph\.microsoft\.com\/v1\.0\/(?:me\/drive\/(?:root:\/|items\/)|drive\/items\/)/.test(url)) {
      return { status: 0, body: "untrusted_personal_drive_url" };
    }
    const body = bodyOf();
    return await withBearer("personal.graph", (token) =>
      fetch(url, {
        method: args.method,
        credentials: "omit",
        redirect: "error",
        headers: { ...(args.headers || {}), Authorization: "Bearer " + token },
        body,
        signal,
      }),
    );
  }

  // The address Graph gave out for one upload is enough on its own, it gets no token.
  if (args.authMode === "upload_part") {
    const response = await fetch(args.url, {
      method: "PUT",
      credentials: "omit",
      headers: args.headers,
      body: bodyOf(),
      signal,
    });
    return await readResponse(response);
  }

  // Personal OneDrive downloads use their own bearer token (never the Skype token), sent in the
  // POST form body with redirect: "error" so the token can never be forwarded on a 307/308.
  if (args.authMode === "personal_content") {
    let parsed;
    try {
      parsed = new URL(args.url || "");
    } catch (error) {
      return { status: 0, body: "invalid_personal_content_url" };
    }
    if (
      parsed.protocol !== "https:" ||
      parsed.port ||
      parsed.hostname.toLowerCase() !== "my.microsoftpersonalcontent.com" ||
      !/^\/personal\/[^/]+\/_layouts\/15\/download\.aspx$/i.test(parsed.pathname)
    ) {
      return { status: 0, body: "untrusted_personal_content_url" };
    }
    return await withBearer("personal.files", (token) =>
      fetch(parsed.href, {
        method: "POST",
        credentials: "omit",
        redirect: "error",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({ access_token: token }).toString(),
        signal,
      }),
    );
  }

  // A token cached by an older script has no AMS host next to it.
  let acquired = await acquireSkype(Boolean(args.upload) && !cache.ams);
  if (acquired.error) return acquired.error;
  if (args.upload) {
    const uploaded = await uploadImage(acquired.token, acquired.ams);
    if (uploaded.status !== 401 || acquired.fresh) return uploaded;
    signal.throwIfAborted();
    acquired = await acquireSkype(true);
    if (acquired.error) return acquired.error;
    return await uploadImage(acquired.token, acquired.ams);
  }
  if (args.authMode === "cookie") {
    const primed = await ensureImageAuthCookie(acquired.token, false);
    if (primed.error) return primed.error;
  }
  const fetchInit = (init) => ({ ...init, signal });
  let built = await buildInit(acquired.token);
  if (built.error) return built.error;
  let response = await send(fetchInit(built.init));
  if (response.status === 401 && (!acquired.fresh || args.authMode === "cookie")) {
    signal.throwIfAborted();
    // Another request may have renewed it already.
    const renewed = cache.token && cache.token !== acquired.token;
    if (!renewed) {
      cache.token = null;
      cache.expires = 0;
    }
    cache.imageAuthExpires = 0;
    acquired = await acquireSkype(!renewed);
    if (acquired.error) return acquired.error;
    if (args.authMode === "cookie") {
      const primed = await ensureImageAuthCookie(acquired.token, true);
      if (primed.error) return primed.error;
    }
    await readEntries();
    built = await buildInit(acquired.token);
    if (built.error) return built.error;
    response = await send(fetchInit(built.init));
  }
  return await readResponse(response);
} catch (error) {
  // Let Session::run_page_script retry when the tab document is still settling after navigation.
  if (error && error.name === "SecurityError") throw error;
  return { status: 0, body: String(error) };
}
