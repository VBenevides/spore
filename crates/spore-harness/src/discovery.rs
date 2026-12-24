//! Immutable session catalogs. Discovery grants schema visibility, never authority.
use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

struct Deferred {
    inner: Arc<dyn Tool>,
    schema: ToolDefinition,
    loaded: AtomicBool,
}
impl Deferred {
    fn validate(&self) -> Result<(), ExecutionError> {
        if serde_json::to_value(self.inner.definition()).ok()
            != serde_json::to_value(&self.schema).ok()
        {
            self.loaded.store(false, Ordering::Release);
            return Err(denied("tool schema changed; rebuild the session catalog"));
        }
        Ok(())
    }
}
#[async_trait]
impl Tool for Deferred {
    fn definition(&self) -> ToolDefinition {
        self.schema.clone()
    }
    fn exposed(&self) -> bool {
        self.loaded.load(Ordering::Acquire)
    }
    fn reset_session(&self) {
        self.loaded.store(false, Ordering::Release);
        self.inner.reset_session();
    }
    fn read_only(&self) -> bool {
        self.inner.read_only()
    }
    fn prompt_snippet(&self) -> Option<&'static str> {
        self.inner.prompt_snippet()
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        if !self.exposed() {
            return Err(ExecutionError::Denied(
                "tool schema has not been loaded for this session".into(),
            ));
        }
        self.validate()?;
        self.inner.execute(arguments, environment, cancel).await
    }
}
struct Discovery {
    catalog: BTreeMap<String, Arc<Deferred>>,
}
#[async_trait]
impl Tool for Discovery {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition { name:"discover_tools".into(),description:"Search deferred tool metadata by one name or substring. Call with {\"query\":\"\"} to list up to 20 deferred tools, or {\"load\":\"exact_name\"} to load one schema. Supply exactly one field. The catalog excludes eager tools already advertised to you and includes deferred tools even after loading. A search match does not load a schema, and an empty result does not mean no native tools exist. Use one substring per query, not a sentence of search terms. For internet research, prefer enabled web_search and url_context over shell HTTP commands such as curl. If their schemas are missing, search for web_search or url_context, then load the exact name before calling it or declaring web research unavailable. Shell network restrictions are separate from server web tool access. Discovery never grants execution permission or bypasses a network restriction. If a web tool is disabled or denied, report the limitation instead of trying another network path. When searching, issue up to 3 discover_tools calls in the same turn with different terms (synonyms, tool names, verbs) because one wrong term can miss the tool.".into(),parameters:json!({"type":"object","properties":{"query":{"type":"string","maxLength":128,"description":"One case-insensitive substring of a deferred tool name or description. Empty lists up to 20 entries."},"load":{"type":"string","maxLength":128,"description":"Exact deferred tool name returned by a query. Load before calling the tool."}},"additionalProperties":false}) }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        arguments: Value,
        _environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let arguments = arguments
            .as_object()
            .ok_or_else(|| denied("discovery arguments must be an object"))?;
        if arguments.len() != 1 {
            return Err(denied("provide exactly one query or load field"));
        }
        if let Some(load) = arguments.get("load") {
            let name = load
                .as_str()
                .filter(|name| !name.is_empty() && name.len() <= 128)
                .ok_or_else(|| denied("invalid load identity"))?;
            let tool = self
                .catalog
                .get(name)
                .ok_or_else(|| denied("unknown or disabled tool"))?;
            tool.validate()?;
            let schema = serde_json::to_string(&tool.definition())
                .map_err(|error| ExecutionError::Failed(error.to_string()))?;
            if schema.len() > 16_000 {
                return Err(denied("tool schema exceeds discovery budget"));
            }
            tool.loaded.store(true, Ordering::Release);
            return Ok(schema);
        }
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| query.len() <= 128)
            .ok_or_else(|| denied("invalid search query"))?
            .to_lowercase();
        let results:Vec<_>=self.catalog.iter().filter_map(|(name,tool)| {
            let definition=tool.definition();
            if !name.to_lowercase().contains(&query) && !definition.description.to_lowercase().contains(&query) { return None; }
            Some(json!({"name":name,"description":spore_agent::tool_description(tool.as_ref()),"loaded":tool.exposed()}))
        }).take(20).collect();
        Ok(
            json!({"results":results,"limit":20,"catalog_scope":"current session only"})
                .to_string(),
        )
    }
}
fn denied(message: &str) -> ExecutionError {
    ExecutionError::Denied(message.into())
}

pub fn configure(
    tools: Vec<Arc<dyn Tool>>,
    names: &[String],
) -> Result<Vec<Arc<dyn Tool>>, ExecutionError> {
    if names.is_empty() {
        return Ok(tools);
    }
    let selected: BTreeSet<_> = names.iter().cloned().collect();
    if names.len() > 32 || selected.len() != names.len() || selected.contains("discover_tools") {
        return Err(denied("invalid deferred tool selection"));
    }
    let mut catalog = BTreeMap::new();
    let mut output = Vec::<Arc<dyn Tool>>::new();
    let mut seen = BTreeSet::new();
    for tool in tools {
        let definition = tool.definition();
        if !seen.insert(definition.name.clone()) || definition.name == "discover_tools" {
            return Err(denied("conflicting discovery tool identity"));
        }
        if selected.contains(&definition.name) {
            if serde_json::to_vec(&definition)
                .map_err(|error| ExecutionError::Failed(error.to_string()))?
                .len()
                > 16_000
            {
                return Err(denied("deferred schema exceeds budget"));
            }
            let deferred = Arc::new(Deferred {
                inner: tool,
                schema: definition.clone(),
                loaded: AtomicBool::new(false),
            });
            catalog.insert(definition.name, deferred.clone());
            output.push(deferred);
        } else {
            output.push(tool);
        }
    }
    if catalog.len() != selected.len() {
        return Err(denied("unknown or disabled deferred tool"));
    }
    output.push(Arc::new(Discovery { catalog }));
    Ok(output)
}
