(async ({requests, resource, scope, marginMs, concurrency, maxBytes, forceRefresh, nestedApp, tenant, expectedUser}) => {
  const fresh = (expires) => expires > Date.now() + marginMs;
  const normalize = (value) => value.toLowerCase().replace(/\/\/+(?=[^/]*$)/, '/');
  const covers = (value, name) => value === name || value === name + '.all';
  const entries = [];
  const sealed = [];
  const locals = [];
  let activeHome = null;
  let opened = 0;
  // Teams web asks the active account to sign in again ("We need you to sign in again").
  const teamsAsksForSignIn = __ASKS_FOR_SIGN_IN__;
  // Behind Defender for Cloud Apps the token request is redirected, and the browser hides most
  // refusals of Microsoft as a plain 'Failed to fetch'. Teams web knows it was refused, so ask
  // its state. Only the real user counts, the dummy-user record can keep an old LoginError.
  // That state can be old, so first see if the sign-in host answers: without network it is no
  // refusal. A no-cors answer can not be read, but it only comes when the host was reached.
  const proxyHidRefusal = async (error) => {
    if (!location.hostname.endsWith('.mcas.ms') || !/^TypeError/.test(error || '')) return false;
    // the active account only, a old record of a other user is no refusal of this one
    return teamsAsksForSignIn(/"InteractionRequired"/) && signInHostAnswers();
  };
  const signInHostAnswers = async () => {
    try {
      await fetch('https://login.microsoftonline.com/common/v2.0/.well-known/openid-configuration',
        {mode: 'no-cors', cache: 'no-store', credentials: 'omit', signal: AbortSignal.timeout(5000)});
      return true;
    } catch (unreachable) { return false; }
  };
  // Behind the proxy every token request of the page is turned away: the proxy sends it back to
  // login.microsoftonline.com with a redirect the page may not read. Teams web gets its own org's
  // tokens in other ways, so this only hurts a guest org, and it does not go away by retrying.
  const proxyBlocksTokens = async (error) =>
    location.hostname.endsWith('.mcas.ms') && /^TypeError/.test(error || '') && signInHostAnswers();
  const take = (key, entry) => {
    if (key.endsWith('active-account-filters') && entry.homeAccountId) activeHome = entry.homeAccountId;
    if (typeof entry.secret === 'string') entries.push(entry);
    if (entry.localAccountId && entry.homeAccountId) locals.push(entry);
  };
  for (let index = 0; index < localStorage.length; index++) {
    const key = localStorage.key(index);
    let entry;
    try { entry = JSON.parse(localStorage.getItem(key)); } catch (error) { continue; }
    if (!entry || typeof entry !== 'object') continue;
    if (entry.id && entry.nonce && entry.data) sealed.push([key, entry]);
    else take(key, entry);
  }
  const plain = entries.length;
  if (sealed.length) {
    const unsealEntries = __UNSEAL__;
    const memo = (window.__rustyTeamsUnsealed = window.__rustyTeamsUnsealed || new Map());
    for (const [key, entry] of await unsealEntries(sealed, memo)) {
      take(key, entry);
      opened++;
    }
  }
  // In a tenant the account is a guest in it has another id, the localAccountId.
  const isExpected = (home) => home.split('.')[0].toLowerCase() === expectedUser.toLowerCase()
    || locals.some((entry) => entry.homeAccountId === home && entry.localAccountId.toLowerCase() === expectedUser.toLowerCase());
  const ownAccount = (entry) => activeHome
    ? entry.homeAccountId === activeHome
    : !expectedUser || isExpected(entry.homeAccountId || '');
  // The home account is also in the entries of a guest tenant, so this holds there as well.
  const homes = activeHome ? [activeHome] : entries.map((entry) => entry.homeAccountId).filter(Boolean);
  const otherAccount = Boolean(expectedUser) && homes.length > 0 && !homes.some(isExpected);
  const homeTenant = (entry) => (entry.homeAccountId || '').split('.')[1];
  // Without a tenant the account's home tenant; a guest tenant is reached with the same account's refresh token.
  const inTenant = (entry) => tenant ? entry.realm === tenant : (!entry.realm || entry.realm === homeTenant(entry));
  const cache = (window.__rustyTeamsTokens = window.__rustyTeamsTokens || {});
  const acquire = async (resource, scope) => {
    // Keep in step with OTHER_ACCOUNT in src/error.rs.
    if (otherAccount) return {token: null, refreshError: 'other_account: the browser is signed in with another account'};
    const base = resource.replace(/\/+$/, '');
    const wanted = (base + '/' + scope).toLowerCase();
    const short = scope.toLowerCase();
    const underResource = (name) => normalize(name).startsWith(base.toLowerCase() + '/');
    const grants = (scopes) => scopes.some(s => (scope === '.default' ? underResource(s) : covers(normalize(s), wanted))
      || (base === 'https://graph.microsoft.com' && covers(s.toLowerCase(), short)));
    const cacheKey = [base, nestedApp ? nestedApp.clientId : '', (nestedApp && nestedApp.scopes) || '', tenant || '', activeHome || expectedUser || ''].join('|');
    let token = null, expiresOn = 0;
    for (const entry of forceRefresh || (nestedApp && nestedApp.scopes) ? [] : entries) {
      if (entry.credentialType !== 'AccessToken' || (entry.tokenType && entry.tokenType !== 'Bearer')) continue;
      if (nestedApp && entry.clientId !== nestedApp.clientId) continue;
      if (!ownAccount(entry) || !inTenant(entry)) continue;
      const expires = Number(entry.expiresOn) * 1000;
      if (!grants((entry.target || '').split(' ')) || !fresh(expires) || expires <= expiresOn) continue;
      token = entry.secret; expiresOn = expires;
    }
    const cached = cache[cacheKey];
    if (!token && !forceRefresh && cached && fresh(cached.expires)) {
      if (grants(cached.scopes) || (nestedApp && nestedApp.scopes)) token = cached.token;
      else return {token: null, refreshError: `the app is not granted ${scope}`};
    }
    const ownRefreshTokens = entries
      .filter(entry => entry.credentialType === 'RefreshToken' && ownAccount(entry));
    const refreshTokens = ownRefreshTokens
      .filter(entry => !entry.expiresOn || Number(entry.expiresOn) * 1000 > Date.now())
      .sort((first, second) => Number(second.lastUpdatedAt || 0) - Number(first.lastUpdatedAt || 0));
    let refreshError = null;
    // A browser app's refresh token lasts a day; Teams renews it in a hidden frame. When that
    // renewal fails, Teams web records it in its own auth state and asks the user to sign
    // in. With every refresh token expired as well, the app cannot renew the session: say so as
    // Microsoft would. Teams may still renew it in its hidden frame, so the app waits a while
    // before it opens the sign-in. A guest org shares the home account's tokens, so its sessions
    // leave this to the home one.
    // With InteractionRequired teams web already removed the refresh token itself, so none is left
    // at all. That only counts when every sealed entry was opened, else it can be in a closed one.
    const sawAllTokens = ownRefreshTokens.length > 0 || opened === sealed.length;
    if (!token && !tenant && !refreshTokens.length && sawAllTokens) {
      // Keep in step with TEAMS_ASKS_TO_SIGN_IN / MICROSOFT_WANTS_THE_USER / ALL_REFRESH_TOKENS_EXPIRED / TEAMS_RENEWS_ITSELF
      // in src/error.rs.
      if (teamsAsksForSignIn(/"InteractionRequired"/) && await signInHostAnswers()) refreshError = 'interaction_required: Teams web asks to sign in again, Microsoft wants the user';
      else if (teamsAsksForSignIn()) refreshError = 'interaction_required: Teams web asks to sign in again';
      else if (ownRefreshTokens.length) refreshError = 'interaction_required: all refresh tokens expired';
      // no refresh token at all (seen on a browser without one): Teams renews its access tokens itself
      // a few minutes after they run out. Its own tokens of this account are there, so it is still
      // signed in, only the token is not renewed yet.
      else if (entries.some(entry => entry.credentialType === 'AccessToken' && ownAccount(entry)))
        refreshError = 'Teams web renews its tokens itself';
    }
    // An earlier refusal (e.g. MFA) is what the app acts on, so a later error does not replace it.
    const refused = () => /invalid_grant|interaction_required/.test(refreshError || '');
    for (const refreshToken of token ? [] : refreshTokens) {
      // Microsoft checks the address of a nested app, but the page must never become Teams itself.
      if (nestedApp && nestedApp.scopes && nestedApp.clientId.toLowerCase() === (refreshToken.clientId || '').toLowerCase()) {
        refreshError = 'not a nested app';
        continue;
      }
      const form = new URLSearchParams({
        client_id: refreshToken.clientId, grant_type: 'refresh_token', refresh_token: refreshToken.secret,
        scope: base + '/.default openid profile offline_access',
      });
      if (nestedApp) {
        form.set('client_id', nestedApp.clientId);
        form.set('brk_client_id', refreshToken.clientId);
        form.set('redirect_uri', nestedApp.redirectUri);
        form.set('brk_redirect_uri', nestedApp.brokerRedirectUri);
        if (nestedApp.scopes) form.set('scope', nestedApp.scopes + ' openid profile offline_access');
        if (nestedApp.claims) form.set('claims', nestedApp.claims);
      }
      try {
        // Defender for Cloud Apps changes the implicit type of a URLSearchParams body to text/plain.
        // Entra then answers 400 without a CORS header, so we set the form type explicitly.
        const response = await fetch(`https://login.microsoftonline.com/${tenant || homeTenant(refreshToken) || 'organizations'}/oauth2/v2.0/token`,
          {method: 'POST', body: form.toString(), headers: {'Content-Type': 'application/x-www-form-urlencoded;charset=UTF-8'}});
        const answer = await response.json();
        if (!response.ok) { if (!refused()) refreshError = [answer.error || `HTTP ${response.status}`, (answer.error_description || '').split(/\r?\n/)[0]].filter(Boolean).join(': '); continue; }
        const scopes = (answer.scope || '').split(' ');
        cache[cacheKey] = {token: answer.access_token, scopes, expires: Date.now() + answer.expires_in * 1000, idToken: answer.id_token};
        if (grants(scopes) || (nestedApp && nestedApp.scopes)) { token = answer.access_token; break; }
        if (!refused()) refreshError = `the app is not granted ${scope}`;
      } catch (error) {
        if (!refused()) refreshError = String(error);
      }
    }
    if (!token && !tenant && await proxyHidRefusal(refreshError)) {
      // not the text of an expired session: this is a refusal, waiting on Teams does not help
      refreshError = 'interaction_required: the renewal was refused behind the proxy';
    }
    if (!token && tenant && await proxyBlocksTokens(refreshError)) {
      // Keep in step with PROXY_BLOCKS_TOKENS in src/error.rs.
      refreshError = 'proxy_blocked: the proxy turns away token requests of the page';
    }
    const {idToken, expires} = (token && cache[cacheKey]) || {};
    return {token, refreshError, idToken, expires};
  };
  const {token, refreshError} = await acquire(resource, scope);
  const page = {visibility: document.visibilityState, plain, sealed: sealed.length, opened};
  if (!token) return {noToken: true, refreshError, page};
  const exchange = (request) => new Promise((resolve) => {
    const separator = '\u001e';
    const {handshake, invocations, doneTypes, timeoutMs} = request.signalr;
    const received = [];
    let socket = null, settled = false, shookHands = false;
    const finish = (status) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try { socket && socket.close(); } catch (error) {}
      resolve({status, body: received});
    };
    const timer = setTimeout(() => finish(504), timeoutMs);
    try {
      socket = new WebSocket(request.url + (request.url.includes('?') ? '&' : '?') + 'access_token=' + encodeURIComponent(token));
    } catch (error) {
      clearTimeout(timer);
      resolve({status: 0, body: String(error)});
      return;
    }
    socket.onopen = () => socket.send(handshake + separator);
    socket.onmessage = (event) => {
      for (const part of String(event.data).split(separator)) {
        let message;
        try { message = part ? JSON.parse(part) : null; } catch (error) { message = null; }
        if (!message) continue;
        if (!shookHands) {
          shookHands = true;
          if (message.error) { received.push(message); finish(502); return; }
          invocations.forEach((invocation) => socket.send(invocation + separator));
          continue;
        }
        if (message.type === 6) { socket.send('{"type":6}' + separator); continue; }
        received.push(message);
        if (doneTypes.includes(message.type)) finish(200);
      }
    };
    socket.onerror = () => finish(0);
    socket.onclose = () => finish(received.length ? 200 : 0);
  });
  // Every copy of a token placeholder gets the token, so each must occur exactly once: a second
  // copy came with data from elsewhere, such as a bot's card or a draft (the session checks this too).
  // Keep in step with AMBIGUOUS_PLACEHOLDER in src/session.rs.
  const ambiguousPlaceholder = 'refused: a token placeholder must occur exactly once';
  const placeholderCount = (texts, placeholder) => placeholder
    ? texts.reduce((total, text) => total + String(text).split(placeholder).length - 1, 0)
    : 0;
  const converse = (request) => new Promise((resolve) => {
    const {stages, placeholder, doneMarker, timeoutMs, keepaliveMs} = request.augloop;
    if (placeholderCount(stages.flatMap((each) => each.send), placeholder) !== 1) {
      resolve({status: 0, body: ambiguousPlaceholder});
      return;
    }
    const received = [];
    let socket = null, settled = false, stage = 0, keepalive = null;
    const finish = (status) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      clearInterval(keepalive);
      try { socket && socket.close(); } catch (error) {}
      resolve({status, body: received});
    };
    const timer = setTimeout(() => finish(504), timeoutMs);
    const sendStage = () => {
      for (const message of stages[stage].send) socket.send(message.split(placeholder).join(token));
    };
    try {
      socket = new WebSocket(request.url);
    } catch (error) {
      clearTimeout(timer);
      resolve({status: 0, body: String(error)});
      return;
    }
    socket.onopen = () => {
      socket.send('~');
      keepalive = setInterval(() => socket.send('~'), keepaliveMs);
      sendStage();
    };
    socket.onmessage = (event) => {
      const text = String(event.data);
      if (text === '~') return;
      let message;
      try { message = JSON.parse(text); } catch (error) { return; }
      const messageId = String(message.messageId || '');
      if (messageId.startsWith('s')) socket.send(JSON.stringify({H_: {T_: 'AugLoop_Session_Protocol_Response', B_: []}, messageId}));
      received.push(message);
      if (message.error) { finish(502); return; }
      if (text.includes(doneMarker)) { finish(200); return; }
      if (stage + 1 < stages.length && messageId === stages[stage].awaitMessageId) {
        stage++;
        sendStage();
      }
    };
    socket.onerror = () => finish(0);
    socket.onclose = () => finish(received.length ? 200 : 0);
  });
  const run = async (request) => {
    if (request.signalr) return exchange(request);
    if (request.augloop) return converse(request);
    try {
      let requestBody = request.body;
      for (const extra of request.bodyTokens || []) {
        if (placeholderCount([requestBody || ''], extra.placeholder) !== 1) return {status: 0, body: ambiguousPlaceholder};
        const granted = await acquire(extra.resource, extra.scope);
        if (!granted.token) return {status: 0, body: `no token for ${extra.resource}`};
        requestBody = requestBody.split(extra.placeholder).join(granted.token);
      }
      const response = await fetch(request.url, {
        method: request.method,
        headers: request.anonymous ? request.headers : {Authorization: 'Bearer ' + token, ...request.headers},
        body: request.bodyBase64 ? Uint8Array.from(atob(request.bodyBase64), (character) => character.charCodeAt(0)) : requestBody,
      });
      if (request.binary && response.ok) {
        const bytes = new Uint8Array(await response.arrayBuffer());
        if (bytes.length > maxBytes) return {status: 413, body: `download is ${bytes.length} bytes, over the ${maxBytes} limit`};
        let binary = '';
        for (let offset = 0; offset < bytes.length; offset += 0x8000) {
          binary += String.fromCharCode.apply(null, bytes.subarray(offset, offset + 0x8000));
        }
        return {status: response.status, body: {base64: btoa(binary), contentType: response.headers.get('Content-Type')}};
      }
      const text = await response.text();
      let body = text;
      try { body = text ? JSON.parse(text) : null; } catch (error) {}
      const location = response.headers.get('Location');
      if (location) {
        if (body === null || body === '') body = {location};
        else if (typeof body === 'object' && body.location == null) body.location = location;
      }
      return {status: response.status, retryAfter: response.headers.get('Retry-After'), body};
    } catch (error) {
      return {status: 0, body: String(error)};
    }
  };
  const results = new Array(requests.length);
  let next = 0;
  const worker = async () => { while (next < requests.length) { const index = next++; results[index] = await run(requests[index]); } };
  await Promise.all(Array.from({length: Math.min(concurrency, requests.length)}, worker));
  return {results};
})
