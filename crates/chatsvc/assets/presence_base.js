let response;
try {
  response = await fetch('https://teams.cloud.microsoft/api/authsvc/v1.0/authz', {
    method: 'POST',
    headers: {Authorization: 'Bearer ' + token},
  });
} catch (error) {
  return {error: 'authz_unreachable'};
}
if (!response.ok) return {error: 'authz_http_' + response.status};
try {
  const gtms = (await response.json()).regionGtms || {};
  return {afd: gtms.presenceUPS || null, direct: gtms.unifiedPresence || null};
} catch (error) {
  return {error: 'authz_shape'};
}
