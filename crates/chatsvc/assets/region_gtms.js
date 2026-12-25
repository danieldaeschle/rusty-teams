const ALLOWED_ORIGINS = [
  'https://teams.cloud.microsoft',
  'https://teams.cloud.microsoft.mcas.ms',
  'https://teams.microsoft.com',
  'https://teams.microsoft.com.mcas.ms',
  'https://gov.teams.microsoft.us',
  'https://dod.teams.microsoft.us',
];
if (!ALLOWED_ORIGINS.includes(location.origin)) {
  return {error: 'authz_untrusted_origin', status: 0, commercialOrigin: false};
}
const commercialOrigin =
  location.origin === 'https://teams.cloud.microsoft' ||
  location.origin === 'https://teams.cloud.microsoft.mcas.ms';
const authzOrigins = commercialOrigin
  ? [location.origin, 'https://teams.microsoft.com']
  : [location.origin];
let response = null;
let lastError = 'authz_unreachable';
let lastStatus = 0;
for (const origin of authzOrigins) {
  try {
    const attempt = await fetch(origin + '/api/authsvc/v1.0/authz', {
      method: 'POST',
      headers: {Authorization: 'Bearer ' + token},
    });
    if (attempt.ok) {
      response = attempt;
      break;
    }
    lastStatus = attempt.status;
    lastError = 'authz_http_' + attempt.status;
    if (attempt.status !== 401) break;
  } catch (error) {
    lastStatus = 0;
    lastError = 'authz_unreachable';
  }
}
if (!response) return {error: lastError, status: lastStatus, commercialOrigin};
try {
  const answer = await response.json();
  return {
    regionGtms: answer.regionGtms || {},
    licenseDetails: answer.licenseDetails || {},
    commercialOrigin,
    origin: location.origin,
    status: 0,
  };
} catch (error) {
  return {error: 'authz_shape', status: 0, commercialOrigin};
}
