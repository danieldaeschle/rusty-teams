// True when Teams web asks the signed-in user to sign in again. Teams web keeps its sign-in state
// in one record per user; a failed renewal records LoginError or InteractionRequired, and the page
// shows "We need you to sign in again". Only the active account's record counts (the user in
// MSAL's active-account-filters; without one, the only record). Teams also keeps a record for an
// org whose tenant login fails, such as a guest org that asks for MFA, and that one says
// LoginError while the user is signed in.
() => {
  const stateKey = /^tmp\.auth\.v1\.(.+)\.UserAuthState\.UserAuthState$/;
  const keys = [];
  for (let index = 0; index < localStorage.length; index++) keys.push(localStorage.key(index) || '');
  let active = null;
  for (const key of keys.filter((key) => key.endsWith('.active-account-filters'))) {
    try {
      const user = String(JSON.parse(localStorage.getItem(key)).homeAccountId || '').split('.')[0].toLowerCase();
      if (user) active = user;
    } catch (error) {}
  }
  const records = keys.filter((key) => stateKey.test(key));
  const own = active
    ? records.filter((key) => key.match(stateKey)[1].toLowerCase() === active)
    : (records.length === 1 ? records : []);
  return own.some((key) => /"(LoginError|InteractionRequired)"/.test(localStorage.getItem(key) || ''));
}
