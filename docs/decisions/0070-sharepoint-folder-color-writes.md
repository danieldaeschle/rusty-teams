---
status: proposed
date: 2026-12-19
superseded-by:
---

# 0070 — SharePoint folder color writes

The folder list uses Graph's expanded listItem fields to read the SharePoint
palette index. No documented Graph write contract for the hidden field is
available. SharePoint's web client was observed issuing POST
`/_api/foldercoloring/stampcolor(DecodedUrl=@a1)`, with an OData-quoted
server-relative path and `SP.FolderColoringInformation` containing a decimal
`ColorHex` string. The public sp-client-core FolderColoringService (commit
117304cd45b9b28382953d4ee6f63f837798217b) corroborates the request shape.

Resolve the selected folder with a fresh Graph ID-based request, check its drive,
parent, name, folder facet, SharePoint site and (when known) session tenant.
Also resolve the parent by ID and validate the item path is exactly its direct child.
Send only to the same validated SharePoint site origin with redirects and automatic
HTTP 401/429 retries disabled. Manual retry resolves both IDs again.
Use the normal existing Session authorization for that SharePoint resource;
do not change app identity, consent, or authentication implementation. A missing
grant or refused authorization is an error, not a reason to try another identity.
Microsoft documents OAuth REST writes without request digests in
https://learn.microsoft.com/sharepoint/dev/sp-add-ins/complete-basic-operations-using-sharepoint-rest-endpoints.

The private endpoint has no documented atomic identity/If-Match guard. A
concurrent rename/replacement between resolution and POST remains possible.
Read back through the Graph collection with the stored field expansion, without
the optional browsing fallback, before showing a confirmed change. The target's
explicit palette index must match; a matching decorator or missing stored field
cannot confirm a write. If the write or readback is uncertain, show an unconfirmed notice. A pending
write survives navigation; report its outcome without replacing unrelated listings.
No optimistic update. The palette uses the existing approximate read colors and the local
appearance opt-in remains independent from the shared folder metadata.
Diagnostics contain only fixed phases, color index, status, elapsed time and
confirmation state. The tester reported two successful real folder color changes
on cumulative experimental build `368c4c8b`. Validation of this isolated PR head
is pending; demo mutates only its fictional library.
