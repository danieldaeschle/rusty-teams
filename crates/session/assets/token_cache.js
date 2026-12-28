// Answers [key, entry] for everything Teams web keeps in localStorage, also for the sealed entries
// it could open. `memo` keeps opened entries by nonce.
async (memo) => {
  const plain = [];
  const sealed = [];
  for (let index = 0; index < localStorage.length; index++) {
    const key = localStorage.key(index) || '';
    let entry;
    try { entry = JSON.parse(localStorage.getItem(key)); } catch (error) { continue; }
    if (!entry || typeof entry !== 'object') continue;
    if (entry.id && entry.nonce && entry.data) sealed.push([key, entry]);
    else plain.push([key, entry]);
  }
  if (!sealed.length) return plain;
  const unsealEntries = __UNSEAL__;
  return plain.concat(await unsealEntries(sealed, memo));
}
