(() => {
  const VERSION = 10;
  const GLOBAL_NAME = '__chatsvcTrouter';
  const BINDING_NAME = '__chatsvcRealtime';
  const EPID_KEY = '__chatsvcEpid';
  const IS_PERSONAL = location.origin === 'https://teams.live.com';
  const REGISTRAR = IS_PERSONAL
    ? 'https://edge.skype.com/registrar/prod/v2/registrations'
    : location.origin + '/registrar/prod/V2/registrations';
  const UI_VERSION = '1415/26091712213';
  const WORKER_REGISTRATION = {appId: 'TeamsCDLWebWorker', templateKey: 'TeamsCDLWebWorker_2.6'};
  const CALLING_REGISTRATION = {appId: 'SkypeSpacesWeb', templateKey: 'SkypeSpacesWeb_2.6'};
  const PING_MS = 30000;
  const SILENCE_LIMIT_MS = 100000;
  const PROOF_WAIT_MS = 4000;
  const REREGISTER_MS = 40 * 60 * 1000;
  const CONNECT_TIMEOUT_MS = 20000;
  const MAX_BACKOFF_MS = 30000;
  const ACTIVITY_DEBOUNCE_MS = 1000;
  const ACTIVITY_ACK_TIMEOUT_MS = 10000;
  const MAX_QUEUE = 200;
  const MAX_PRESENCE_ENTRIES = 1000;
  const MAX_PRESENCE_FIELD = 128;
  const MAX_SENDER_NAME = 256;
  const FORWARD_CALLBACKS = false;
  const RINGABLE = false;
  const CALLBACK_PREFIX = 'callAgent/';
  const CALLBACK_REPLY_TIMEOUT_MS = 5000;

  const ALLOWED_ORIGINS = [
    'https://teams.cloud.microsoft',
    'https://teams.cloud.microsoft.mcas.ms',
    'https://teams.microsoft.com',
    'https://teams.microsoft.com.mcas.ms',
    'https://teams.live.com',
    'https://gov.teams.microsoft.us',
    'https://dod.teams.microsoft.us',
  ];
  if (window.top !== window || !ALLOWED_ORIGINS.includes(location.origin)) return;
  const existing = window[GLOBAL_NAME];
  if (existing && existing.version === VERSION) return;
  if (existing) existing.shutdown();

  const loadEpid = () => {
    try {
      const stored = sessionStorage.getItem(EPID_KEY);
      if (stored) return stored;
      const created = crypto.randomUUID();
      sessionStorage.setItem(EPID_KEY, created);
      return created;
    } catch (error) {
      return crypto.randomUUID();
    }
  };

  const state = {
    token: null, host: null, registrar: REGISTRAR, epid: loadEpid(), socket: null, ready: false,
    closed: false, activity: 'inactive', sentActivity: null, activityAckId: 0, activityTimer: null, activityResendTimer: null, proofTimer: null, connectTimer: null, pendingReplies: new Map(), ackCounter: 0, lastFrameAt: 0, registeredAt: 0, retry: 0, reconnectTimer: null, queue: [],
  };

  const flush = () => {
    const sink = window[BINDING_NAME];
    if (typeof sink !== 'function') return;
    while (state.queue.length) {
      try { sink(JSON.stringify(state.queue[0])); } catch (error) { return; }
      state.queue.shift();
    }
  };
  const forward = (message) => {
    if (state.closed) return;
    state.queue.push(message);
    if (state.queue.length > MAX_QUEUE) state.queue.shift();
    flush();
  };
  const status = (kind, detail) => forward({channel: 'status', kind, detail: detail || ''});
  const announceEndpoint = () => forward({channel: 'endpoint', endpointId: state.epid, trouterUri: state.surl + '/unifiedPresenceService'});
  const headerValue = (headers, name) => {
    const key = Object.keys(headers || {}).find((candidate) => candidate.toLowerCase() === name.toLowerCase());
    return key === undefined ? null : String(headers[key]);
  };
  const answer = (id, status, body) => {
    const pending = state.pendingReplies.get(id);
    if (pending === undefined) return false;
    clearTimeout(pending.timer);
    state.pendingReplies.delete(id);
    send('3:::' + JSON.stringify({id, status, headers: pending.headers, body: body || ''}));
    return true;
  };
  const forwardCallback = (request, path) => {
    const headers = request.headers || {};
    const echoed = {};
    for (const name of ['X-Microsoft-Skype-Chain-ID', 'trouter-request']) {
      const value = headerValue(headers, name);
      if (value !== null) echoed[name] = value;
    }
    const correlation = headerValue(headers, 'MS-CV');
    if (correlation !== null) echoed['MS-CV'] = correlation + '.0';
    const timer = setTimeout(() => answer(request.id, 200, ''), CALLBACK_REPLY_TIMEOUT_MS);
    state.pendingReplies.set(request.id, {timer, headers: echoed});
    forward({channel: 'callback', requestId: request.id, path,
      contentEncoding: headerValue(headers, 'X-Microsoft-Skype-Content-Encoding'),
      body: typeof request.body === 'string' ? request.body : JSON.stringify(request.body === undefined ? null : request.body)});
  };

  const conversationOf = (resource) => {
    const link = (resource && (resource.conversationLink || resource.to || resource.id)) || '';
    const match = /conversations\/([^;\/?]+)/.exec(String(link));
    const raw = match ? match[1] : String(link).split(';')[0];
    try { return decodeURIComponent(raw); } catch (error) { return raw; }
  };
  const classify = (resourceType, messageType) => {
    if (resourceType === 'NewMessage') {
      if (/^Control\/(Clear)?Typing/.test(messageType)) return 'typing';
      if (messageType === 'ThreadActivity/MemberConsumptionHorizonUpdate') return 'read_receipt';
      if (messageType === 'ThreadActivity/PinnedItemsUpdate') return 'pins_changed';
      if (/^ThreadActivity\//.test(messageType)) return 'thread_activity';
      return /^Control\//.test(messageType) ? 'control' : 'new_message';
    }
    if (resourceType === 'MessageUpdate') return 'message_update';
    if (resourceType === 'ThreadUpdate') return 'thread_update';
    if (/^(New|Update|Delete)Draft$/.test(resourceType)) return 'drafts_changed';
    return 'other';
  };
  const typingDetails = (resource) => {
    const sender = /\/contacts\/8:orgid:([0-9a-f-]{1,64})\/?$/i.exec(String((resource && resource.from) || ''));
    const name = resource && resource.imdisplayname;
    return {
      typing: /^Control\/ClearTyping/.test(String((resource && resource.messagetype) || '')) ? 'clear' : 'start',
      senderId: sender ? sender[1] : null,
      senderName: typeof name === 'string' ? name.slice(0, MAX_SENDER_NAME) : null,
    };
  };
  const forwardNotification = (path, body) => {
    const receivedAt = Date.now();
    if (path === 'unifiedPresenceService') {
      const cut = (value) => (typeof value === 'string' ? value.slice(0, MAX_PRESENCE_FIELD) : null);
      const entries = ((body && Array.isArray(body.presence)) ? body.presence : []).slice(0, MAX_PRESENCE_ENTRIES)
        .map((entry) => ({mri: cut(entry && entry.mri), availability: cut(entry && entry.presence && entry.presence.availability),
          activity: cut(entry && entry.presence && entry.presence.activity),
          outOfOffice: !!(entry && entry.presence && entry.presence.calendarData && entry.presence.calendarData.isOutOfOffice)}))
        .filter((entry) => entry.mri && entry.availability);
      if (entries.length) forward({channel: 'presence', entries});
      return;
    }
    const resource = body && body.resource;
    const resourceType = String((body && body.resourceType) || path || 'unknown').slice(0, 64);
    const eventKind = path === 'messaging' ? classify(resourceType, String((resource && resource.messagetype) || '')) : 'other';
    const messageLike = eventKind === 'new_message' || eventKind === 'message_update';
    forward({
      channel: 'event', resourceType, eventKind, receivedAt,
      conversationId: resource ? conversationOf(resource) || null : null,
      messageId: messageLike && resource.id ? String(resource.id) : null,
      ...(eventKind === 'typing' ? typingDetails(resource) : {}),
    });
  };

  const parseFrame = (data) => {
    const match = /^(\d):([^:]*):([^:]*)(?::([\s\S]*))?$/.exec(data);
    return match ? {type: match[1], data: match[4] || ''} : null;
  };
  const send = (text) => { if (state.socket && state.socket.readyState === 1) state.socket.send(text); };
  const sendEvent = (name, args) => send(`5:${++state.ackCounter}+::` + JSON.stringify({name, args}));
  const transmitActivity = (resend) => {
    clearTimeout(state.activityTimer);
    clearTimeout(state.activityResendTimer);
    if (!state.ready) return;
    sendEvent('user.activity', [{state: state.activity, cv: crypto.randomUUID()}]);
    state.sentActivity = state.activity;
    state.activityAckId = state.ackCounter;
    if (!resend) state.activityResendTimer = setTimeout(() => transmitActivity(true), ACTIVITY_ACK_TIMEOUT_MS);
  };
  const setActivity = (next) => {
    if (next !== 'active' && next !== 'inactive') return;
    state.activity = next;
    clearTimeout(state.activityTimer);
    if (!state.ready || next === state.sentActivity) return;
    state.activityTimer = setTimeout(() => transmitActivity(false), ACTIVITY_DEBOUNCE_MS);
  };
  const acknowledgeActivity = (data) => {
    if (Number.parseInt(data, 10) === state.activityAckId) clearTimeout(state.activityResendTimer);
  };

  const register = async (surl) => {
    state.surl = surl || state.surl;
    const registration = RINGABLE ? CALLING_REGISTRATION : WORKER_REGISTRATION;
    const body = {
      clientDescription: {appId: registration.appId, aesKey: '', languageId: 'en-US', platform: 'chrome',
        templateKey: registration.templateKey, platformUIVersion: UI_VERSION,
        ...(RINGABLE ? {productContext: IS_PERSONAL ? 'TFL' : ''} : {})},
      registrationId: state.epid, nodeId: '',
      transports: {TROUTER: [{context: '', path: state.surl, ttl: 3600}]},
    };
    const headers = IS_PERSONAL
      ? {'X-Skypetoken': state.token, 'Content-Type': 'application/json', Accept: 'application/json, text/javascript'}
      : {Authorization: 'Bearer ' + state.token, 'X-MS-Migration': 'True',
          'Content-Type': 'application/json', Accept: 'application/json, text/javascript'};
    const response = await fetch(state.registrar, {
      method: 'POST', body: JSON.stringify(body),
      headers,
    });
    if (!response.ok) throw new Error('registrar_http_' + response.status);
  };
  const registerDetail = (error) => (/^registrar_http_\d+$/.test(error && error.message) ? error.message : 'registrar_failed');

  const socketUrl = () => {
    const clientInfo = JSON.stringify({cv: '2026.36.01.1', ua: 'TeamsCDL', hr: '', v: UI_VERSION});
    return `wss://${state.host}/v4/c?tc=${encodeURIComponent(clientInfo)}&timeout=40&epid=${state.epid}`
      + `&ccid=&cor_id=${crypto.randomUUID()}&con_num=${Date.now()}_0`;
  };

  const scheduleReconnect = () => {
    if (state.closed || state.reconnectTimer) return;
    state.retry++;
    const delay = Math.min(MAX_BACKOFF_MS, 1000 * 2 ** state.retry);
    state.reconnectTimer = setTimeout(() => { state.reconnectTimer = null; connect(); }, delay);
  };

  const onFrame = async (socket, message) => {
    state.lastFrameAt = Date.now();
    if (state.proofTimer) {
      clearTimeout(state.proofTimer);
      state.proofTimer = null;
    }
    const packet = parseFrame(String(message.data));
    if (!packet) return;
    if (packet.type === '1') {
      send('5:::' + JSON.stringify({name: 'user.authenticate',
        args: [{headers: {'X-Ms-Test-User': 'False', Authorization: 'Bearer ' + state.token, 'X-MS-Migration': 'True'}}]}));
    } else if (packet.type === '2') {
      send('2::');
    } else if (packet.type === '5') {
      let event;
      try { event = JSON.parse(packet.data); } catch (error) { return; }
      if (event.name === 'trouter.connected') {
        try {
          await register(event.args[0].surl);
          if (state.closed || state.socket !== socket) return;
          state.registeredAt = Date.now();
          state.ready = true;
          transmitActivity(false);
          state.retry = 0;
          announceEndpoint();
          status('connected');
        } catch (error) {
          status('error', registerDetail(error));
          socket.close();
        }
      } else if (event.name === 'trouter.message_loss') {
        sendEvent('trouter.processed_message_loss', event.args);
        const dropped = (event.args && event.args[0] && event.args[0].droppedIndicators) || [];
        status('message_loss', dropped.map((indicator) => String(indicator.tag)).join(',').slice(0, 200));
      }
    } else if (packet.type === '6') {
      acknowledgeActivity(packet.data);
    } else if (packet.type === '3') {
      let request;
      try { request = JSON.parse(packet.data); } catch (error) { return; }
      const path = String(request.url || '').replace(/^\/v4\/f\/[^/]+\//, '');
      if (FORWARD_CALLBACKS && path.startsWith(CALLBACK_PREFIX)) {
        forwardCallback(request, path);
        return;
      }
      send('3:::' + JSON.stringify({id: request.id, status: 200, headers: {}, body: ''}));
      let body = null;
      try { body = JSON.parse(request.body); } catch (error) {}
      if (FORWARD_CALLBACKS && body && typeof body.evt === 'number') {
        forward({channel: 'callback', requestId: request.id, path: '', contentEncoding: null,
          body: typeof request.body === 'string' ? request.body : JSON.stringify(request.body)});
        return;
      }
      forwardNotification(path, body);
    }
  };

  const dropDeadSocket = (socket) => {
    if (state.socket !== socket) return;
    clearTimeout(state.connectTimer);
    state.connectTimer = null;
    clearTimeout(state.proofTimer);
    state.proofTimer = null;
    state.socket = null;
    state.ready = false;
    clearTimeout(state.activityTimer);
    clearTimeout(state.activityResendTimer);
    if (!state.closed) status('disconnected', 'no_answer_to_probe');
    try { socket.close(); } catch (error) {}
    if (!state.closed) {
      clearTimeout(state.reconnectTimer);
      state.reconnectTimer = null;
      state.retry = 0;
      connect();
    }
  };

  const confirmAlive = () => {
    if (state.closed) return;
    if (!state.socket) {
      clearTimeout(state.reconnectTimer);
      state.reconnectTimer = null;
      state.retry = 0;
      connect();
      return;
    }
    if (!state.ready) return;
    if (state.proofTimer) return;
    const socket = state.socket;
    if (socket.readyState !== 1) {
      dropDeadSocket(socket);
      return;
    }
    transmitActivity(true);
    state.proofTimer = setTimeout(() => dropDeadSocket(socket), PROOF_WAIT_MS);
  };

  const connect = () => {
    if (state.closed || state.socket || !state.token || !state.host) return;
    const socket = state.socket = new WebSocket(socketUrl());
    state.ready = false;
    state.lastFrameAt = Date.now();
    clearTimeout(state.connectTimer);
    const timer = state.connectTimer = setTimeout(() => { if (!state.ready && state.socket === socket) socket.close(); }, CONNECT_TIMEOUT_MS);
    socket.onmessage = (message) => { onFrame(socket, message); };
    socket.onerror = () => {};
    socket.onclose = () => {
      clearTimeout(timer);
      if (state.socket !== socket) return;
      state.connectTimer = null;
      clearTimeout(state.proofTimer);
      state.proofTimer = null;
      const wasReady = state.ready;
      state.socket = null;
      state.ready = false;
      clearTimeout(state.activityTimer);
      clearTimeout(state.activityResendTimer);
      if (!state.closed) status('disconnected', wasReady ? 'closed' : 'connect_failed');
      scheduleReconnect();
    };
  };

  const maintain = setInterval(() => {
    if (!state.socket || state.socket.readyState !== 1) return;
    if (Date.now() - state.lastFrameAt > SILENCE_LIMIT_MS) { state.socket.close(); return; }
    sendEvent('ping', []);
    if (state.ready && Date.now() - state.registeredAt > REREGISTER_MS) {
      const {socket, registeredAt} = state;
      // Another ping can renew the registration before this request finishes.
      const current = () => state.socket === socket && socket.readyState === 1 && state.registeredAt === registeredAt;
      register().then(() => {
        if (current()) state.registeredAt = Date.now();
      }, (error) => {
        if (!current()) return;
        status('error', registerDetail(error));
        socket.close();
      });
    }
  }, PING_MS);

  const shutdown = () => {
    state.closed = true;
    clearInterval(maintain);
    clearTimeout(state.reconnectTimer);
    clearTimeout(state.connectTimer);
    clearTimeout(state.proofTimer);
    clearTimeout(state.activityTimer);
    clearTimeout(state.activityResendTimer);
    for (const pending of state.pendingReplies.values()) clearTimeout(pending.timer);
    state.pendingReplies.clear();
    if (state.socket) state.socket.close();
    if (window[GLOBAL_NAME] === api) delete window[GLOBAL_NAME];
  };

  const api = {
    version: VERSION,
    ensure: (config) => {
      state.token = config.token;
      state.host = config.host;
      if (config.registrar) {
        try {
          const discovered = new URL(config.registrar, location.origin);
          if (discovered.origin === location.origin || (IS_PERSONAL && discovered.origin === 'https://edge.skype.com')) {
            state.registrar = discovered.href.replace(/\/$/, '');
          }
        } catch (error) {}
      }
      setActivity(config.activity);
      connect();
      if (state.ready) {
        announceEndpoint();
        status('connected', 'reattached');
      }
      flush();
      return state.ready ? 'ready' : state.socket ? 'connecting' : 'waiting';
    },
    // Whether events arrive: the socket is open and the endpoint registered.
    ready: () => state.ready && !!state.socket && state.socket.readyState === 1,
    shutdown,
    setActivity,
    resendActivity: () => transmitActivity(false),
    confirmAlive,
    reply: (id, status, body) => answer(id, status, body),
    stop: async () => {
      const ownsGlobal = window[GLOBAL_NAME] === api;
      shutdown();
      let unregistered = null;
      if (state.token) {
        try {
          const deleteHeaders = IS_PERSONAL
            ? {'X-Skypetoken': state.token}
            : {Authorization: 'Bearer ' + state.token, 'X-MS-Migration': 'True'};
          const response = await fetch(`${state.registrar}/${state.epid}`, {
            method: 'DELETE', headers: deleteHeaders});
          unregistered = response.status;
        } catch (error) {}
      }
      if (ownsGlobal) {
        try { sessionStorage.removeItem(EPID_KEY); } catch (error) {}
      }
      return {unregistered};
    },
  };
  window[GLOBAL_NAME] = api;
})();
