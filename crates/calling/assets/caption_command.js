const ALLOWED_ORIGINS = [
  'https://teams.cloud.microsoft',
  'https://teams.cloud.microsoft.mcas.ms',
  'https://teams.microsoft.com',
  'https://teams.microsoft.com.mcas.ms',
  'https://gov.teams.microsoft.us',
  'https://dod.teams.microsoft.us',
];
if (!ALLOWED_ORIGINS.includes(location.origin)) {
  return {error: 'authz_untrusted_origin'};
}
const commercialOrigin =
  location.origin === 'https://teams.cloud.microsoft' ||
  location.origin === 'https://teams.cloud.microsoft.mcas.ms';
const authzOrigins = commercialOrigin
  ? [location.origin, 'https://teams.microsoft.com']
  : [location.origin];
let authz = null;
let lastError = 'authz_unreachable';
for (const origin of authzOrigins) {
  try {
    const attempt = await fetch(origin + '/api/authsvc/v1.0/authz', {
      method: 'POST',
      headers: {Authorization: 'Bearer ' + token},
    });
    if (attempt.ok) {
      authz = attempt;
      break;
    }
    lastError = 'authz_http_' + attempt.status;
    if (attempt.status !== 401) break;
  } catch (error) {
    lastError = 'authz_unreachable';
  }
}
if (!authz) return {error: lastError};
let skypeToken = null;
try {
  skypeToken = (await authz.json()).tokens.skypeToken;
} catch (error) {
  return {error: 'authz_shape'};
}
if (!skypeToken) return {error: 'authz_no_skype_token'};
const recorder = await acquire(args.recorderResource, args.recorderScope);
if (!recorder.token) return {error: 'no_recorder_token'};
let response;
try {
  response = await fetch(args.url, {
    method: 'POST',
    headers: {
      Authorization: 'Bearer ' + recorder.token,
      'X-Skypetoken': skypeToken,
      requestid: args.requestId,
      'x-microsoft-skype-chain-id': args.chainId,
      'content-type': 'application/json',
    },
    body: JSON.stringify({...args.body, participantSkypeToken: skypeToken}),
  });
} catch (error) {
  return {error: 'command_unreachable'};
}
return {status: response.status};
