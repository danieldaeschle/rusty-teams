const objects = args.base + 'v1/objects/';
const auth = {Authorization: 'skype_token ' + skypeCache.token, 'x-ms-client-version': '1415/1.0.0.2018090100'};
// A refused skype token is dropped so the caller's next attempt asks authz for a new one.
const refused = (status) => {
  if (status === 401) delete skypeCache.token;
};
const mode = args.create.sharingMode === 'Unknown' && args.create.sharingMode;
const resumable = args.content === 'original';
try {
  const created = await fetch(objects, {
    method: 'POST',
    headers: {...auth, 'Content-Type': 'application/json', Accept: 'application/json', ...(mode && {'x-ams-post-sharing-mode': mode})},
    body: JSON.stringify(args.create),
  });
  refused(created.status);
  if (!created.ok) return {status: created.status, body: 'create_' + (await created.text()).slice(0, 300)};
  const id = (await created.json()).id;
  const decoded = (base64) => Uint8Array.from(atob(base64), (character) => character.charCodeAt(0));
  const put = (content, headers, body) => fetch(objects + encodeURIComponent(id) + '/content/' + content, {
    method: 'PUT',
    headers: {...auth, 'Content-Type': 'application/octet-stream', ...headers},
    body,
  });
  for (const aside of args.asides) {
    try {
      await put(aside.content, aside.language ? {'x-ams-meta-user-languages': aside.language} : {}, decoded(aside.base64));
    } catch (error) {
      // The message goes out without it, as in Teams.
    }
  }
  const bytes = decoded(args.base64);
  let status = 0;
  for (const [first, last] of args.parts) {
    const range = {'Content-Range': `bytes ${first}-${last}/${bytes.length}`, ...(resumable && {'X-AMS-Resumable-Upload-Supported': 'true'})};
    const stored = await put(args.content, range, bytes.slice(first, last + 1));
    refused(stored.status);
    if (!stored.ok) return {status: stored.status, body: 'put_' + (await stored.text()).slice(0, 300)};
    status = stored.status;
  }
  return {status, body: {id}};
} catch (error) {
  return {status: 0, body: String(error)};
}
