---
status: proposed
date: 2026-12-28
superseded-by:
---

# ADR 0124: Manage access changes only verified direct grants

## Context

Part of [#1127](https://github.com/danieldaeschle/rusty-teams/issues/1127). The maintainer agreed to use documented Microsoft Graph permission operations with a conservative SharePoint read-only eligibility check [in #1753](https://github.com/danieldaeschle/rusty-teams/pull/1753#issuecomment-8163579449). Graph may return only the permissions visible to the caller, so they are not a complete access audit.

## Decision

The People, Groups and Links views display returned permissions. A person with a verified direct grant may be changed between read and write or have that direct grant removed with explicit confirmation. Unknown, inherited, owner, self, group and link grants remain read-only. No new delegated permission is requested. Unsupported cases can be inspected in SharePoint.

Public Microsoft API references used by the named Manage access modules:

| Public API | Use | Graph replacement? |
|---|---|---|
| SharePoint `GET {site}/_api/web/currentuser` ([current user](https://learn.microsoft.com/en-us/previous-versions/office/sharepoint-visio/jj245893(v=office.15))) | Identify the requesting site user | No equivalent site-local identity in the Graph permission response |
| SharePoint `GET {site}/_api/web/lists(guid'{listId}')/items({id})` ([effective permissions](https://learn.microsoft.com/en-us/previous-versions/office/sharepoint-visio/jj245814(v=office.15)) and [unique role assignments](https://learn.microsoft.com/en-us/openspecs/sharepoint_protocols/ms-csomspt/0a7be68c-a6ad-4b82-9ec2-e51892ced2f5)) | Read the item's existing permission context | Not represented by Graph's business permission resource |
| SharePoint `GET {site}/_api/web/lists(guid'{listId}')/items({id})/RoleAssignments/GetByPrincipalId({principalId})` ([role assignment](https://learn.microsoft.com/en-us/previous-versions/office/sharepoint-visio/jj245676(v=office.15))) | Read an existing direct grant | No documented cross-service grant mapping |
| Microsoft Graph [update permission](https://learn.microsoft.com/en-us/graph/api/permission-update?view=graph-rest-1.0), [delete permission](https://learn.microsoft.com/en-us/graph/api/permission-delete?view=graph-rest-1.0) | Change or remove the verified direct grant | Already Graph |

## Consequences

The UI reports a refused or changed grant and reloads the list without retrying the mutation. Removing a direct grant does not imply removal of group or other access. All tests run on synthetic data; the maintainer will perform the disposable-library integration test before merge.
