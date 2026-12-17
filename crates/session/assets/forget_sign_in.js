(() => {
  if (!/^teams\.(cloud\.microsoft|microsoft\.com)(\.mcas\.ms)?$/.test(location.hostname)) return false;
  const asks = Object.keys(localStorage).some((key) =>
    /^tmp\.auth\.v1\.(?!dummy-user).+\.UserAuthState\.UserAuthState$/.test(key)
      && /"(LoginError|InteractionRequired)"/.test(localStorage.getItem(key) || ''));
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
