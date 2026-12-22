// True when Teams web asks the signed-in user to sign in again. Teams web keeps its sign-in state
// in one record per user; a failed renewal records LoginError or InteractionRequired, and the page
// shows "We need you to sign in again". Teams also keeps a `dummy-user-<tenant>-<id>` record for an
// org whose tenant login fails, such as a guest org that asks for MFA, and that one says LoginError
// while the user is signed in: it never counts. The active account's record counts (the user in
// MSAL's active-account-filters, the last filter that has a record); without one, every other
// record does. `states` narrows which recorded state counts, both by default.
(states = /"(LoginError|InteractionRequired)"/) => {
  const stateKey = /^tmp\.auth\.v1\.(.+)\.UserAuthState\.UserAuthState$/;
  const keys = [];
  for (let index = 0; index < localStorage.length; index++) keys.push(localStorage.key(index) || '');
  const user = (key) => key.match(stateKey)[1].toLowerCase();
  const records = keys.filter((key) => stateKey.test(key) && !user(key).startsWith('dummy-user-'));
  let own = [];
  for (const key of keys.filter((key) => key.endsWith('active-account-filters'))) {
    try {
      const active = String(JSON.parse(localStorage.getItem(key)).homeAccountId || '').split('.')[0].toLowerCase();
      const mine = records.filter((record) => user(record) === active);
      if (active && mine.length) own = mine;
    } catch (error) {}
  }
  if (!own.length) own = records;
  return own.some((key) => states.test(localStorage.getItem(key) || ''));
}
