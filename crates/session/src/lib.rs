mod app;
mod approval;
mod error;
mod events;
mod extensions;
mod forget_sign_in;
mod http;
mod login_ended;
pub mod msal_key;
mod native;
mod page_script;
mod park_clock;
pub mod personal_account;
pub mod personal_handoff;
mod request;
mod request_count;
mod scope;
mod session;
mod strict_archive_metadata;
mod strict_content;
mod strict_permissions;
#[cfg(test)]
mod test_tab;
pub mod token_plane;
mod trace;
mod transport;
pub mod trusted_url;
pub mod user_realm;

pub use app::{
    App, MCAS_SUFFIX, RETIRED_HOSTS, Target, find_app_tab, has_login_tab, is_login_url,
    is_mcas_url, is_provider_url, unproxied_host,
};
pub use approval::ApprovalTransport;
pub use error::{
    Error, Result, text_asks_for_sign_in, text_network_failed, text_sign_in_pending,
    text_wants_the_user,
};
pub use events::{CallReason, TabChannel, TabCommand, TabControl, TabEvent, TabEvents};
pub use forget_sign_in::{AfterForget, forget_sign_in_script, sign_in_again_script};
pub use native::ensure_crypto_provider;
pub use page_script::token_acquirer_script;
pub use park_clock::{MAX_PARK_FAILURES, ParkClock};
pub use personal_account::{
    OS_SSO_TOOK_PERSONAL_ACCOUNT, PERSONAL_SIGN_IN_EXPRESSION, PersonalAccountCheck,
    PersonalSignIn, TENANT_HINTS_EXPRESSION, TenantHints, check_personal_account,
    is_consumer_token_refused, is_personal_terms_page, parse_personal_sign_in, parse_tenant_hints,
    personal_accounts_match, ready_personal_account,
};
pub use request::{
    ApiResponse, AugloopExchange, AugloopStage, BodyToken, Method, Request, SignalrExchange,
    is_policy_refusal,
};
pub use request_count::take_request_counts;
pub use scope::{GRAPH, IC3, NestedApp, PRESENCE, SPACES, Scope};
pub use session::{
    ASKS_FOR_SIGN_IN_SCRIPT, DEFAULT_ENDPOINT, PERSONAL_SESSION_WITHDRAWN, Session, SessionConfig,
    SessionEpochGuard, SessionLifetime, TOKEN_CACHE_SCRIPT, TabHold, UNSEAL_SCRIPT,
};
pub use strict_archive_metadata::{
    ArchiveChildrenCursor, ArchiveMetadataEntry, ArchiveMetadataError, ArchiveMetadataKind,
    ArchiveMetadataReply, ArchiveMetadataRequest,
};
pub use strict_content::{GraphContentError, GraphContentRead, VerifiedLibraryFile};
pub use strict_permissions::{
    AccessLink, AccessLinkScope, AccessLinkType, AccessOrigin, AccessOverviewError,
    AccessPermission, AccessPrincipal, AccessPrincipalKind, AccessRole, LibraryAccessOverview,
    PermissionChange, PermissionMutationProof, PermissionMutationRefusal, PermissionMutationResult,
};
pub use token_plane::{CONSUMER_TENANT_ID, CONSUMERS_AUTHORITY, TokenPlane, TokenTransport};
pub use trace::{RequestTrace, TraceSink};
pub use transport::{
    BoxFuture, CdpTransport, Diagnosis, ExpectedUser, OpenedTab, PageLease, Transport,
};
pub use user_realm::{RealmKind, classify_realm_json};
