use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router,
};
use t3fleet_core::{Call, Filter, Reason, Reply, Request};

#[derive(Clone)]
struct Bridge {
    tool_router: ToolRouter<Self>,
}
async fn forward(call: Call) -> Result<CallToolResult, rmcp::ErrorData> {
    #[cfg(windows)]
    let result = t3fleet_local::pipe::call(call).await;
    #[cfg(unix)]
    let result = match std::env::var_os("T3FLEET_SOCKET_DIR") {
        Some(dir) => t3fleet_local::socket::call(std::path::Path::new(&dir), call).await,
        None => Err(std::io::ErrorKind::NotFound.into()),
    };
    let reply = result.unwrap_or(Reply::Blocked(Reason::LocalUnavailable));
    Ok(CallToolResult::structured(serde_json::json!(reply)))
}
#[tool_router]
impl Bridge {
    #[tool(
        description = "Read cached T3 Fleet mappings, machine setup and policy. Never contacts a sandbox."
    )]
    async fn sandbox_list(
        &self,
        Parameters(filter): Parameters<Filter>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        forward(Call::List(filter)).await
    }
    #[tool(
        description = "Prepare only for actual work after confirming the mapped T3 link is unreachable. Supply expected_key and expected_environment from sandbox_list. Use action poll with the original UUID to observe. Running is power only. Cancel detaches one waiter. Runtime and connected never wake."
    )]
    async fn sandbox_prepare(
        &self,
        Parameters(request): Parameters<Request>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        forward(Call::Prepare(request)).await
    }
}
#[tool_handler]
impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = Bridge {
        tool_router: Bridge::tool_router(),
    }
    .serve(rmcp::transport::stdio())
    .await?;
    server.waiting().await?;
    Ok(())
}
