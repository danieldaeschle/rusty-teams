const authzOrigins = [location.origin];
if (location.origin !== 'https://teams.microsoft.com') {
  authzOrigins.push('https://teams.microsoft.com');
}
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
    lastError = 'authz_unreachable';
  }
}
if (!response) return {error: lastError, status: lastStatus};
try {
  const answer = await response.json();
  return {regionGtms: answer.regionGtms || {}};
} catch (error) {
  return {error: 'authz_shape', status: 0};
}
