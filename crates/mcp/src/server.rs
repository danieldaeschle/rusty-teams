use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::Request;
use axum::middleware::from_fn_with_state;
use axum::response::Response;
use axum::routing::{any, get};
use axum::{Extension, Router};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::auth::{AuthState, MAX_BODY_BYTES, READ_ONLY_PATH, RUN_PATH, healthz, require_auth};
use crate::hub::AgentHub;
use crate::source::TeamsSource;
use crate::tokens::{Grant, Issued};
use crate::tools::TeamsTools;

type McpService = StreamableHttpService<TeamsTools, LocalSessionManager>;

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error(
        "port {port} is already in use, choose another port in rusty-teams Settings > MCP and CLI"
    )]
    PortInUse { port: u16 },
    #[error("cannot start the MCP server on port {port}: {source}")]
    Bind { port: u16, source: std::io::Error },
}

pub struct ServerHandle {
    pub addr: SocketAddr,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl ServerHandle {
    pub async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}

fn server_config(auth: &AuthState, stop: CancellationToken) -> StreamableHttpServerConfig {
    let mut config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(auth.allowed_hosts())
        .with_allowed_origins(auth.allowed_origins());
    config.cancellation_token = stop;
    config.max_request_body_bytes = MAX_BODY_BYTES;
    config
}

/// One MCP service per agent token, so an agent sees only connections it opened itself and the
/// tools behind them know whose token it was.
#[derive(Clone)]
struct AgentServices {
    auth: AuthState,
    source: Arc<dyn TeamsSource>,
    shutdown: CancellationToken,
    by_token: Arc<Mutex<HashMap<String, McpService>>>,
}

impl AgentServices {
    fn service(&self, issued: Issued) -> McpService {
        let mut by_token = self
            .by_token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(service) = by_token.get(&issued.token) {
            return service.clone();
        }
        let stop = self.shutdown.child_token();
        let (hub, source) = (self.auth.hub.clone(), self.source.clone());
        let service = StreamableHttpService::new(
            move || {
                let (hub, source) = (hub.clone(), source.clone());
                Ok(match &issued.grant {
                    Grant::ReadOnly => TeamsTools::read_only(hub, source),
                    Grant::Session(id) => TeamsTools::for_session(hub, source, id.clone()),
                })
            },
            Default::default(),
            server_config(&self.auth, stop.clone()),
        );
        by_token.insert(issued.token.clone(), service.clone());
        let by_token = self.by_token.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = issued.revoked.cancelled() => stop.cancel(),
                () = stop.cancelled() => {}
            }
            by_token
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&issued.token);
        });
        service
    }
}

async fn serve_agent(
    State(services): State<AgentServices>,
    Extension(issued): Extension<Issued>,
    request: Request<Body>,
) -> Response {
    services
        .service(issued)
        .handle(request)
        .await
        .map(Body::new)
}

pub async fn start(
    hub: Arc<AgentHub>,
    source: Arc<dyn TeamsSource>,
    port: u16,
    token: String,
) -> Result<ServerHandle, ServerError> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|source| match source.kind() {
            std::io::ErrorKind::AddrInUse => ServerError::PortInUse { port },
            _ => ServerError::Bind { port, source },
        })?;
    let addr = listener
        .local_addr()
        .map_err(|source| ServerError::Bind { port, source })?;
    let auth = AuthState {
        port: addr.port(),
        token,
        hub: hub.clone(),
    };
    let shutdown = CancellationToken::new();
    let commands = crate::command::router(hub.clone(), source.clone());
    let agents = AgentServices {
        auth: auth.clone(),
        source: source.clone(),
        shutdown: shutdown.clone(),
        by_token: Arc::default(),
    };
    let service: McpService = StreamableHttpService::new(
        move || Ok(TeamsTools::new(hub.clone(), source.clone())),
        Default::default(),
        server_config(&auth, shutdown.child_token()),
    );
    let router = Router::new()
        .route(READ_ONLY_PATH, any(serve_agent))
        .route(RUN_PATH, any(serve_agent))
        .with_state(agents)
        .nest_service("/mcp", service)
        .nest(crate::command::COMMAND_ROUTE, commands)
        .layer(from_fn_with_state(auth, require_auth))
        .route("/healthz", get(healthz));
    let graceful = shutdown.clone();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move { graceful.cancelled_owned().await })
            .await;
    });
    Ok(ServerHandle {
        addr,
        shutdown,
        task,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::ops::Range;
    use std::sync::Arc;

    use store::{MessageRecord, Store};

    use crate::hub::AgentHub;
    use crate::policy::AgentPolicy;
    use crate::remote::ToolSession;
    use crate::source::{
        EncodedImage, MessageExtras, PresenceInfo, SourceError, SourceFuture, TeamsSource,
    };
    use crate::tools::PANEL_READ_ONLY_TOOLS;
    use crate::{McpEndpoint, start};

    struct EmptySource(Arc<Store>);

    impl TeamsSource for EmptySource {
        fn store(&self) -> Result<Arc<Store>, SourceError> {
            Ok(self.0.clone())
        }

        fn me_id(&self) -> Option<String> {
            None
        }

        fn presences<'a>(&'a self, _people: &'a [String]) -> SourceFuture<'a, Vec<PresenceInfo>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn message_extras(
            &self,
            _message: &MessageRecord,
            _my_user_id: Option<&str>,
        ) -> MessageExtras {
            MessageExtras::default()
        }

        fn image<'a>(
            &'a self,
            _message: &'a MessageRecord,
            _image_id: &'a str,
            _max_edge: u32,
        ) -> SourceFuture<'a, EncodedImage> {
            Box::pin(async { Err(SourceError::Unsupported("image")) })
        }

        fn load_older(&self, _conversation_id: String) -> SourceFuture<'_, ()> {
            Box::pin(async { Err(SourceError::Unsupported("load_older")) })
        }

        fn reaction_supported(&self, _emoji: &str) -> bool {
            false
        }

        fn image_dimensions(&self, _bytes: &[u8]) -> Option<(u32, u32)> {
            None
        }

        fn rendered_text(&self, markdown: &str) -> String {
            markdown.to_owned()
        }

        fn plain_mention_spans(
            &self,
            _markdown: &str,
            names: &[String],
            _ignore_case: bool,
        ) -> Vec<Vec<Range<usize>>> {
            vec![Vec::new(); names.len()]
        }

        fn refresh_recent(&self, _conversation_ids: Vec<String>) -> SourceFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn readonly_endpoint_exposes_only_panel_read_tools() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (ui_tx, _ui_rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store.clone(), AgentPolicy::default(), ui_tx);
        let read_only_token = hub.tokens().read_only("panel");
        let handle = start(
            hub,
            Arc::new(EmptySource(store)),
            0,
            "full-secret".to_owned(),
        )
        .await
        .unwrap();
        let port = handle.addr.port();

        let readonly = ToolSession::connect(&McpEndpoint {
            url: format!("http://127.0.0.1:{port}/mcp-readonly"),
            token: read_only_token.clone(),
        })
        .await
        .unwrap();
        let readonly_names: HashSet<String> = readonly
            .tools()
            .await
            .unwrap()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        let expected: HashSet<String> = PANEL_READ_ONLY_TOOLS
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        assert_eq!(readonly_names, expected);

        let write_attempt = readonly.call("write_message", "{}").await;
        assert!(write_attempt.is_err());

        // The read-only token must be rejected with 401 on the full /mcp endpoint.
        let full_with_readonly_token = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}/mcp"))
            .header("Authorization", format!("Bearer {read_only_token}"))
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(
            full_with_readonly_token.status(),
            reqwest::StatusCode::UNAUTHORIZED
        );

        let full = ToolSession::connect(&McpEndpoint {
            url: format!("http://127.0.0.1:{port}/mcp"),
            token: "full-secret".to_owned(),
        })
        .await
        .unwrap();
        let full_names: HashSet<String> = full
            .tools()
            .await
            .unwrap()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert!(full_names.contains("write_message"));
        assert!(full_names.contains("add_reaction"));

        handle.shutdown().await;
    }
}
