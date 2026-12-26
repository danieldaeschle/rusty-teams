use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ClientConfig};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Map, Value};

use crate::McpEndpoint;

#[derive(Clone, Debug, PartialEq)]
pub struct ListedTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    /// The tool says it changes nothing.
    pub read_only: bool,
}

pub struct ToolSession {
    client: rmcp::service::RunningService<rmcp::RoleClient, ClientConfig>,
}

impl ToolSession {
    pub async fn connect(endpoint: &McpEndpoint) -> Result<Self, String> {
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(endpoint.url.clone())
                .auth_header(endpoint.token.clone()),
        );
        let client = ClientConfig::default()
            .serve(transport)
            .await
            .map_err(|error| error.to_string())?;
        Ok(Self { client })
    }

    pub async fn tools(&self) -> Result<Vec<ListedTool>, String> {
        let tools = self
            .client
            .list_all_tools()
            .await
            .map_err(|error| error.to_string())?;
        Ok(tools
            .into_iter()
            .map(|tool| ListedTool {
                name: tool.name.to_string(),
                description: tool.description.unwrap_or_default().to_string(),
                parameters: Value::Object(tool.input_schema.as_ref().clone()),
                read_only: tool
                    .annotations
                    .as_ref()
                    .and_then(|annotations| annotations.read_only_hint)
                    == Some(true),
            })
            .collect())
    }

    pub async fn call(&self, name: &str, arguments: &str) -> Result<String, String> {
        let arguments = if arguments.trim().is_empty() {
            Map::new()
        } else {
            serde_json::from_str::<Value>(arguments)
                .ok()
                .and_then(|parsed| parsed.as_object().cloned())
                .ok_or_else(|| "arguments are not a JSON object".to_owned())?
        };
        let params = CallToolRequestParams::new(name.to_owned()).with_arguments(arguments);
        let result = self
            .client
            .call_tool(params)
            .await
            .map_err(|error| error.to_string())?;
        let text = result
            .content
            .iter()
            .filter_map(|content| content.as_text().map(|text| text.text.clone()))
            .collect::<Vec<_>>()
            .join("\n");
        if result.is_error == Some(true) {
            return Err(if text.is_empty() {
                format!("{name} failed")
            } else {
                text
            });
        }
        Ok(text)
    }
}
