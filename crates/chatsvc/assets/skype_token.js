const skypeAccounts = (window.__rustyTeamsSkypeAccounts ||= new Map());
const skypeAccount = JSON.stringify([activeHome, tenant]);
const skypeCache = skypeAccounts.get(skypeAccount) || {};
skypeAccounts.set(skypeAccount, skypeCache);
if (!skypeCache.token || skypeCache.expires <= Date.now() + 60000) {
  const spaces = await acquire('https://api.spaces.skype.com', 'authorization.readwrite');
  if (!spaces.token) return {status: 0, body: 'no token for authsvc'};
  const ALLOWED_ORIGINS = [
    'https://teams.cloud.microsoft',
    'https://teams.cloud.microsoft.mcas.ms',
    'https://teams.microsoft.com',
    'https://teams.microsoft.com.mcas.ms',
    'https://gov.teams.microsoft.us',
    'https://dod.teams.microsoft.us',
  ];
  if (!ALLOWED_ORIGINS.includes(location.origin)) {
    return {status: 0, body: 'authz_untrusted_origin'};
  }
  const commercialOrigin =
    location.origin === 'https://teams.cloud.microsoft' ||
    location.origin === 'https://teams.cloud.microsoft.mcas.ms';
  const authzOrigins = commercialOrigin
    ? [location.origin, 'https://teams.microsoft.com']
    : [location.origin];
  let response = null;
  let lastError = 'authz_unreachable';
  for (const origin of authzOrigins) {
    try {
      const attempt = await fetch(origin + '/api/authsvc/v1.0/authz', {
        method: 'POST',
        headers: {Authorization: 'Bearer ' + spaces.token},
      });
      if (attempt.ok) {
        response = attempt;
        break;
      }
      lastError = 'authz_http_' + attempt.status;
      if (attempt.status !== 401) break;
    } catch (error) {
      lastError = 'authz_unreachable';
    }
  }
  if (!response) return {status: 0, body: lastError};
  try {
    const answer = await response.json();
    skypeCache.token = answer.tokens.skypeToken;
    skypeCache.expires = Date.now() + Number(answer.tokens.expiresIn || 0) * 1000;
    skypeCache.chatService = answer.regionGtms.chatService;
  } catch (error) {
    return {status: 0, body: 'authz_shape'};
  }
}
