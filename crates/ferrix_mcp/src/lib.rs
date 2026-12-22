//! Native sandbox MCP service. A single session serializes mutations and owns its world.
mod capture;
mod state;
use base64::{Engine, engine::general_purpose::STANDARD};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParam, CallToolResult, Content, ListToolsResult, PaginatedRequestParam,
        ServerCapabilities, ServerInfo, Tool,
    },
    service::RequestContext,
};
use schemars::JsonSchema;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use state::{History, Layout, Query, Session, Step, Sync, Transaction};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Inspect {}

fn spec<T: JsonSchema>(name: &'static str, description: &'static str) -> Tool {
    Tool::new(
        name,
        description,
        schemars::schema_for!(T)
            .as_object()
            .expect("object schema")
            .clone(),
    )
}
/// Machine-readable schemas for the CLI and MCP transport.
#[must_use]
pub fn tools() -> Vec<Tool> {
    vec![
        spec::<Query>(
            "ecs_query",
            "Read the revision, UI and entities in SceneId order. Optional exact filters are ANDed.",
        ),
        spec::<Transaction>(
            "ecs_apply_tx",
            "Atomically edit the in-memory scene at the queried revision. Use stable positive integer IDs. Move sets local translation only. Unsaved starter requires cube 2. Rotations are normalized XYZW.",
        ),
        spec::<History>(
            "scene_history",
            "Undo or redo one transaction, reload or playtest batch in memory. Disk is unchanged.",
        ),
        spec::<Sync>(
            "scene_diff_sync",
            "Diff in-memory ECS against disk or starter scene. Explicit save or reload requires revision. Save writes .ferrix/sandbox.ron only. UI and ticks are session-local.",
        ),
        spec::<Step>(
            "playtest_step",
            "Run 1 to 600 fixed 60 Hz velocity integration ticks. Optional cube_velocity replaces cube input in units per second.",
        ),
        spec::<Layout>(
            "ui_apply_tx",
            "Replace the inspection overlay with a validated tree of solid RGB panels at the given revision. 768x512, parent-relative pixels, max 128 panels and 8 levels. Empty clears.",
        ),
        spec::<Inspect>(
            "viewport_inspect",
            "Capture the current sandbox cube (ID 2), grid and session panels as a 768x512 PNG with scene metadata. Other entities are metadata only.",
        ),
    ]
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| e.to_string())
}

#[derive(Clone)]
pub struct Server(Arc<Mutex<Session>>);
impl Server {
    /// Open the editor's saved scene, falling back to the bundled sandbox.
    /// # Errors
    /// Returns an error for an unreadable or invalid saved scene.
    pub fn open(root: &Path) -> Result<Self, String> {
        Ok(Self(Arc::new(Mutex::new(Session::open(
            root.join(".ferrix/sandbox.ron"),
        )?))))
    }

    /// Execute a typed tool request in this session without a transport.
    /// # Errors
    /// Rejects unknown tools, malformed input, stale revisions and invalid scenes.
    pub fn execute(&self, name: &str, args: Value) -> Result<CallToolResult, String> {
        if !args.is_object() {
            return Err("expected an argument object".into());
        }
        let mut session = self.0.lock().map_err(|_| "session unavailable")?;
        let result = match name {
            "ecs_query" => session.query(&parse(args)?)?,
            "ecs_apply_tx" => session.edit(parse(args)?)?,
            "scene_history" => session.history(&parse(args)?)?,
            "scene_diff_sync" => session.sync(&parse(args)?)?,
            "playtest_step" => session.step(&parse(args)?)?,
            "ui_apply_tx" => session.layout(parse(args)?)?,
            "viewport_inspect" => {
                let _: Inspect = parse(args)?;
                let (meta, model, panels) = session.inspect()?;
                drop(session);
                let bytes = capture::png(model, &panels).map_err(|e| e.to_string())?;
                let mut out = CallToolResult::structured(meta);
                out.content
                    .push(Content::image(STANDARD.encode(bytes), "image/png"));
                return Ok(out);
            }
            _ => return Err("unknown tool".into()),
        };
        Ok(CallToolResult::structured(result))
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerInfo {
        let instructions = "Use ecs_query first. Edits stay in memory until scene_diff_sync save.";
        ServerInfo {
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            instructions: Some(instructions.into()),
            ..ServerInfo::default()
        }
    }
    fn list_tools(
        &self,
        _: Option<PaginatedRequestParam>,
        _: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> {
        std::future::ready(Ok(ListToolsResult::with_all_items(tools())))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParam,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let server = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            server.execute(
                &request.name,
                Value::Object(request.arguments.unwrap_or_default()),
            )
        })
        .await
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(result.unwrap_or_else(|e| CallToolResult::structured_error(json!({"error":e}))))
    }
}
