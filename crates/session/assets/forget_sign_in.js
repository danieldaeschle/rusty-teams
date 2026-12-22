(() => {
  if (!/^(teams\.(cloud\.microsoft|microsoft\.com)|(gov|dod)\.teams\.microsoft\.us)(\.mcas\.ms)?$/.test(location.hostname)) return false;
  // the active account only, a old record of a other user must not wipe a healthy login
  const asks = (__ASKS_FOR_SIGN_IN__)();
  if (!asks) return false;
  const dead = (key, value) => {
    if (key.startsWith('msal.') || key.startsWith('tmp.auth.v1.')) return true;
    let entry;
    try { entry = JSON.parse(value); } catch (error) { return false; }
    if (!entry || typeof entry !== 'object') return false;
    return typeof entry.credentialType === 'string' || Boolean(entry.homeAccountId && entry.authorityType)
      || Boolean(entry.id && entry.nonce && entry.data);
  };
  for (const storage of [localStorage, sessionStorage]) {
    for (const key of Object.keys(storage)) {
      if (dead(key, storage.getItem(key) || '')) storage.removeItem(key);
    }
  }
  location.replace(__NEXT__);
  return true;
})()
