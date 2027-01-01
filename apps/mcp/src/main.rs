use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router,
};
use t3fleet_core::{
    Call, Filter, LeaseOwner, LeaseRequest, ReadinessRequest, Reason, Reply, Request,
    ScheduleRequest,
};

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
        description = "Only for an explicit T3 Fleet readiness prompt with wake consent. Read local T3 origin first. Omit report to claim the one-time target, then report one targeted t3_environment_read using that exact target. No power, settings, or permission changes."
    )]
    async fn sandbox_readiness(
        &self,
        Parameters(request): Parameters<ReadinessRequest>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        forward(Call::Readiness(request)).await
    }

    #[tool(
        description = "Local simulation only. Place a ready job or reconcile its submission by job UUID. T3 verifies access and source before begin_submission. Delegate only on dispatch_permit=true. Never infer refusal from a lost reply."
    )]
    async fn sandbox_schedule(
        &self,
        Parameters(request): Parameters<ScheduleRequest>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        forward(Call::Schedule(request)).await
    }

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
    #[tool(
        description = "Record one explicit job after T3 access and target checks, before delegation. Supply the exact mapping, key and environment. Retry unchanged. A lease does not verify access or wake a machine."
    )]
    async fn sandbox_lease_acquire(
        &self,
        Parameters(request): Parameters<LeaseRequest>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        forward(Call::LeaseAcquire(request)).await
    }
    #[tool(
        description = "Read a recorded job by its UUID, original origin and project. This is local lease status only, independent of T3 task state."
    )]
    async fn sandbox_lease_status(
        &self,
        Parameters(owner): Parameters<LeaseOwner>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        forward(Call::LeaseStatus(owner)).await
    }
    #[tool(
        description = "Release only this job after confirming it ended or never started. Never release an uncertain submission. Does not cancel a task, detach a waiter or stop a machine."
    )]
    async fn sandbox_lease_release(
        &self,
        Parameters(owner): Parameters<LeaseOwner>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        forward(Call::LeaseRelease(owner)).await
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
    let mut tool_router = Bridge::tool_router();
    if std::env::args_os().nth(1).as_deref() != Some("--simulate-scheduling".as_ref()) {
        tool_router.remove_route("sandbox_schedule");
    }
    let server = Bridge { tool_router }
        .serve(rmcp::transport::stdio())
        .await?;
    server.waiting().await?;
    Ok(())
}
