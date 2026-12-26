use super::super::fixtures::EventSummary;
use super::*;
use crate::{
    codex_adapter::CodexAdapter,
    codex_client::{CodexAppServerClient, CodexLaunchConfig},
    provider::{ModelCapabilities, ProviderConversationState, ProviderId},
    provider_runtime::{
        BindingSnapshot, ProviderRuntime, RunOutcome, RuntimeExecutor, WorkspaceAccess,
    },
    provider_tool_loop::{DurableToolCompletion, RunGate},
};

async fn profile(fx: &RuntimeFixture, model: &str) -> Result<CodexLaunchConfig> {
    // The elevated Windows sandbox is registered against the app's Codex home.
    // Keep the conversation new and the workspace disposable, without copying credentials.
    let auth = PathBuf::from(env::var_os("EUD_CODEX_LIVE_AUTH_JSON").context("app auth")?);
    ensure!(auth.is_file(), "app auth missing");
    let launch = CodexLaunchConfig {
        profile_dir: auth.parent().context("app profile")?.to_owned(),
        executable: env::var("EUD_CODEX_LIVE_EXECUTABLE")?.into(),
        executable_args: Vec::new(),
        large_context_models: Default::default(),
    };
    let mut config = fx.dirs.load_config()?;
    config.starcraft_path = fx.root.to_string_lossy().into_owned();
    fx.dirs.save_config(&config)?;
    let (mut server, _events) = CodexAppServerClient::spawn_app_server(
        &fx.root,
        &launch,
        None,
        WorkspaceAccess::Read,
        false,
        None,
    )
    .await
    .map_err(|_| anyhow!("app-server start"))?;
    let entries = tokio::time::timeout(Duration::from_secs(60), server.list_models())
        .await?
        .map_err(|_| anyhow!("model/list"))?;
    ensure!(
        entries.iter().any(|entry| entry.model == model),
        "model not in model/list"
    );
    server
        .ensure_workspace_sandbox(&fx.root)
        .await
        .map_err(|_| anyhow!("Windows sandbox unavailable before model turn"))?;
    Ok(launch)
}

#[tokio::test]
#[ignore = "authenticated model inventory only"]
async fn check_model() -> Result<()> {
    let fx = RuntimeFixture::new("inventory");
    profile(&fx, &env::var("EUD_CODEX_LIVE_MODEL")?).await?;
    Ok(())
}

pub(super) async fn run(fx: &RuntimeFixture, prompt: &str) -> Result<Value> {
    let model = env::var("EUD_CODEX_LIVE_MODEL")?;
    let launch = profile(fx, &model).await?;
    let binding = BindingSnapshot {
        provider: ProviderId::Codex,
        model: model.clone(),
        reasoning: None,
        base_url: None,
        capabilities: Some(ModelCapabilities {
            tool_calls: true,
            strict_structured_output: true,
            native_compaction: true,
            ..Default::default()
        }),
        conversation: ProviderConversationState::Codex { thread_id: None },
    };
    let adapter = Box::new(CodexAdapter::new(fx.root.clone(), launch));
    let mut runtime = ProviderRuntime::new(
        adapter,
        binding.clone(),
        fx.dirs.clone(),
        fx.root.clone(),
        fx.tools.clone(),
        fx.cancellation.subscribe(),
        fx.events.clone(),
    )
    .map_err(|_| anyhow!("runtime"))?;
    fx.tools
        .register_write_request("evaluation")
        .map_err(|e| anyhow!(e))?;
    let mut request = fx.foreground(binding, 1);
    request.turn.workspace_access = WorkspaceAccess::Write;
    let baseline = crate::engine::build_system_prompt(
        prompt,
        &[],
        "[project state]\nproject.eap, src/main.eps",
        None,
    );
    request.turn.text = format!("{baseline}\n\n[user message]\n{prompt}");
    request.policy.active_deadline = Some(Duration::from_secs(300));
    request.policy.max_tool_rounds = 40;
    request.policy.max_output_bytes = 1024 * 1024;
    let start = Instant::now();
    let outcome = runtime.run_foreground(request).await;
    let ms = start.elapsed().as_millis();
    let status = match outcome {
        RunOutcome::Completed { .. } => "completed",
        RunOutcome::Failed(crate::provider_runtime::ProviderRuntimeError::TimedOut) => "timeout",
        RunOutcome::Failed(_) => "provider_error",
        RunOutcome::Cancelled => "cancelled",
        RunOutcome::IterationBoundary { .. } => "boundary",
        _ => "unexpected_outcome",
    };
    let total = fx
        .events
        .snapshot()
        .into_iter()
        .filter_map(|e| match e {
            EventSummary::Usage(n) => n,
            _ => None,
        })
        .last();
    let gate = RunGate::new(
        fx.identity(1),
        fx.tools.clone(),
        WorkspaceAccess::Write,
        None,
    );
    let receipt = gate
        .receipt_path()
        .and_then(|p| fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| {
            serde_json::from_value::<Vec<DurableToolCompletion>>(v["completions"].clone()).ok()
        });
    let calls = receipt.as_ref().map(|calls| {
        calls
            .iter()
            .map(|c| json!({"name":c.name,"error":c.is_error}))
            .collect::<Vec<_>>()
    });
    Ok(
        json!({"model":model,"provider":"codex","completed":status=="completed","outcome":status,
        "durationMs":ms,"tokens":total,"tools":calls}),
    )
}
