// A page whose localStorage is sealed as MSAL.js does it. `pairs` are [key, entry].
const sealedPage = async (pairs) => {
  const base64 = (bytes) => Buffer.from(bytes).toString('base64url');
  const secret = crypto.getRandomValues(new Uint8Array(32));
  const base = await crypto.subtle.importKey('raw', secret, 'HKDF', false, ['deriveKey']);
  const store = new Map();
  for (const [key, entry] of pairs) {
    const nonce = crypto.getRandomValues(new Uint8Array(16));
    const derived = await crypto.subtle.deriveKey(
      {name: 'HKDF', salt: nonce, hash: 'SHA-256', info: new TextEncoder().encode('')},
      base, {name: 'AES-GCM', length: 256}, false, ['encrypt']);
    const data = await crypto.subtle.encrypt({name: 'AES-GCM', iv: new Uint8Array(12)}, derived,
      new TextEncoder().encode(JSON.stringify(entry)));
    store.set(key, JSON.stringify({id: 'key-1', nonce: base64(nonce), data: base64(data)}));
  }
  global.window = global;
  global.document = {cookie: 'msal.cache.encryption=' + encodeURIComponent(JSON.stringify({id: 'key-1', key: base64(secret)}))};
  global.localStorage = {
    get length() { return store.size; },
    key(index) { return [...store.keys()][index]; },
    getItem(key) { return store.get(key) ?? null; },
  };
};
