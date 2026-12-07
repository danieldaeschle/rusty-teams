const objects = args.base + 'v1/objects/';
const auth = {Authorization: 'skype_token ' + skypeCache.token, 'x-ms-client-version': '1415/1.0.0.2018090100'};
try {
  const created = await fetch(objects, {
    method: 'POST',
    headers: {...auth, 'Content-Type': 'application/json', Accept: 'application/json'},
    body: JSON.stringify({
      type: 'avatar/group',
      permissions: {[args.conversationId]: ['read']},
    }),
  });
  if (!created.ok) return {status: created.status, body: 'create_' + (await created.text()).slice(0, 2000)};
  const id = (await created.json()).id;
  // AMS makes the avatar_fullsize and avatar_fullsize_transparent views from the `avatar` content itself.
  const bytes = Uint8Array.from(atob(args.jpeg), (character) => character.charCodeAt(0));
  const stored = await fetch(objects + encodeURIComponent(id) + '/content/avatar', {
    method: 'PUT',
    headers: {...auth, 'Content-Type': 'application/octet-stream', 'Content-Range': `bytes 0-${bytes.length - 1}/${bytes.length}`},
    body: bytes,
  });
  if (!stored.ok) return {status: stored.status, body: 'put_avatar_' + (await stored.text()).slice(0, 2000)};
  return {status: 200, body: {id}};
} catch (error) {
  return {status: 0, body: String(error)};
}
