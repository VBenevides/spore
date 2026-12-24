//! Direct Rust Pi-style tools with host-owned filesystem, receipts and execution.
use super::*;
use spore_agent::native::{Composition, Runtime, Source};

pub fn compose(composition: &Composition, metadata: &Value) -> Result<Vec<Arc<dyn Tool>>, String> {
    let runtime = composition.runtime()?;
    let receipts = Arc::new(Mutex::new(ReceiptBook {
        explicit_edits_only: composition.source("tools") == Source::Pi,
        ..Default::default()
    }));
    let pi_definitions: Vec<ToolDefinition> = serde_json::from_value(metadata["tools"].clone())
        .map_err(|_| "Invalid embedded Spore tool definitions.")?;
    Ok(["read", "write", "edit", "bash", "search", "ast_search"]
        .into_iter()
        .filter_map(|name| {
            let definition = pi_definitions.iter().find(|t| t.name == name).cloned();
            if definition.is_none() {
                return (composition.source("tools") == Source::Spore)
                    .then(|| Arc::new(Builtin(name, receipts.clone())) as Arc<dyn Tool>);
            }
            Some(Arc::new(ComposedTool {
                native: Builtin(name, receipts.clone()),
                runtime: runtime.clone(),
                composition: composition.clone(),
                definition: definition.unwrap(),
            }) as Arc<dyn Tool>)
        })
        .collect())
}
struct ComposedTool {
    native: Builtin,
    runtime: Runtime,
    composition: Composition,
    definition: ToolDefinition,
}

impl ComposedTool {
    async fn read_pi(
        &self,
        args: &Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        use spore_agent::native::pi;
        let map = args
            .as_object()
            .ok_or_else(|| ExecutionError::Denied("read requires an object".into()))?;
        if map
            .keys()
            .any(|k| !matches!(k.as_str(), "path" | "offset" | "limit"))
        {
            return Err(ExecutionError::Denied("unknown read argument".into()));
        }
        let path = args["path"]
            .as_str()
            .ok_or_else(|| ExecutionError::Denied("read requires string path".into()))?;
        let number = |name: &str, default: usize| -> Result<usize, ExecutionError> {
            match args.get(name) {
                None => Ok(default),
                Some(value) => value
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok())
                    .filter(|v| *v > 0)
                    .ok_or_else(|| {
                        ExecutionError::Denied(format!("{name} must be a positive whole number"))
                    }),
            }
        };
        let start = number("offset", 1)?;
        let limit = number("limit", usize::MAX)?;
        let key = receipt_key(environment, path);
        let event = self.native.begin_plain_receipt(&key)?;
        let output = environment
            .execute(
                Operation::ReadRawSlice {
                    path: path.into(),
                    offset: start,
                    limit,
                },
                cancel.clone(),
            )
            .await?;
        if output.exit_code != 0 || output.truncated {
            return Err(ExecutionError::Failed(
                "The Spore read snapshot is unavailable.".into(),
            ));
        }
        let snapshot: Value = serde_json::from_str(&output.stdout)
            .map_err(|_| ExecutionError::Failed("invalid read snapshot".into()))?;
        let text = snapshot["text"]
            .as_str()
            .ok_or_else(|| ExecutionError::Failed("invalid read text".into()))?;
        let line_count = snapshot["lines"]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| ExecutionError::Failed("invalid read line count".into()))?;
        let plain_lines = snapshot["plain_lines"]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| ExecutionError::Failed("invalid read line count".into()))?;
        if start > line_count {
            return Err(ExecutionError::Failed(format!(
                "Offset {start} is beyond end of file ({line_count} lines total)"
            )));
        }
        let end = start
            .saturating_sub(1)
            .saturating_add(limit)
            .min(line_count);
        let (mut shown, truncated) = pi::truncate(text, false);
        let count = if text.is_empty() {
            1
        } else {
            shown.split_terminator('\n').count()
        };
        if !cancel.is_cancelled() && count > 0 {
            let last = start
                .saturating_add(count)
                .saturating_sub(1)
                .min(plain_lines);
            if last >= start || text.is_empty() && start == 1 {
                let version = snapshot["version"]
                    .as_str()
                    .ok_or_else(|| ExecutionError::Failed("invalid read version".into()))?
                    .to_owned();
                self.native
                    .1
                    .lock()
                    .map_err(|_| ExecutionError::Denied("receipt lock failed".into()))?
                    .record_read(
                        &key,
                        Receipt {
                            version,
                            start,
                            end: last,
                        },
                        event,
                    );
            }
        }
        if truncated {
            if count == 0 {
                shown = format!(
                    "[Line {start} exceeds 50KB limit; no partial-line edit receipt granted.]"
                );
            } else {
                shown.push_str(&format!(
                    "\n\n[Showing lines {start}-{} of {}. Use offset={} to continue.]",
                    start + count - 1,
                    line_count,
                    start + count
                ));
            }
        } else if end < line_count {
            shown.push_str(&format!(
                "\n\n[{} more lines in file. Use offset={} to continue.]",
                line_count - end,
                end + 1
            ));
        }
        if cancel.is_cancelled() {
            return Err(ExecutionError::Failed("cancelled".into()));
        }
        Ok(shown)
    }

    /// A successful whole-file `write` starts a new generation for the path.
    /// The model supplied the full text, so the host records a receipt for it.
    /// The version is the digest of the bytes written. Files that a single
    /// `read` could not show in full get no receipt and need a real `read`.
    fn record_written_content(&self, key: &str, content: &str) {
        use sha2::{Digest, Sha256};
        const MAX_RECEIPT_BYTES: usize = 50 * 1024;
        let Ok(mut book) = self.native.1.lock() else {
            return;
        };
        let (_, event) = book.begin_mutation(key);
        let lines = content.lines().count();
        if content.len() > MAX_RECEIPT_BYTES
            || lines > interface::READ_LINE_CAP as usize
            || content.contains('\0')
        {
            return;
        }
        book.record_read(
            key,
            Receipt {
                version: format!("{:x}", Sha256::digest(content.as_bytes())),
                start: 1,
                end: lines,
            },
            event,
        );
    }
}

// Observe the real execution result without bypassing any Builtin shell policy,
// capture storage, inspection classification, or environment admission checks.
struct ShellCapture<'a> {
    inner: &'a dyn ExecutionEnvironment,
    output: Mutex<Option<spore_policy::ExecutionOutput>>,
}
#[async_trait]
impl ExecutionEnvironment for ShellCapture<'_> {
    fn isolation(&self) -> spore_policy::Isolation {
        self.inner.isolation()
    }
    fn workspace(&self) -> Option<&std::path::Path> {
        self.inner.workspace()
    }
    fn capture_directory(&self) -> Option<(&std::path::Path, &std::path::Path)> {
        self.inner.capture_directory()
    }
    fn quota(&self) -> spore_policy::quota::QuotaReport {
        self.inner.quota()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<spore_policy::ExecutionOutput, ExecutionError> {
        let shell = matches!(
            operation,
            Operation::Shell { .. } | Operation::Inspect { .. }
        );
        let output = self.inner.execute(operation, cancel).await?;
        if shell {
            *self
                .output
                .lock()
                .map_err(|_| ExecutionError::Failed("shell result unavailable".into()))? =
                Some(output.clone());
        }
        Ok(output)
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl Tool for ComposedTool {
    fn definition(&self) -> ToolDefinition {
        if self.composition.source("tool_schemas") == Source::Pi {
            self.definition.clone()
        } else {
            self.native.definition()
        }
    }
    fn read_only(&self) -> bool {
        self.native.read_only()
    }
    fn parallel_safe(&self) -> bool {
        self.composition.source("tools") == Source::Spore
            && self.composition.source("tool_output") == Source::Spore
            && self.native.parallel_safe()
    }
    fn prompt_snippet(&self) -> Option<&'static str> {
        if self.composition.source("tools") == Source::Spore
            && self.composition.source("tool_schemas") == Source::Spore
        {
            self.native.prompt_snippet()
        } else {
            None
        }
    }
    fn reset_session(&self) {
        self.native.reset_session();
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let native_args = interface::arguments(self.native.0, arguments)?;
        if self.native.0 == "read" && native_args.get("files").is_some() {
            return self.native.execute(native_args, environment, cancel).await;
        }
        if self.composition.source("tools") == Source::Spore {
            let output = self
                .native
                .execute(native_args.clone(), environment, cancel.clone())
                .await?;
            if self.composition.source("tool_output") == Source::Spore {
                return Ok(output);
            }
            let paths: Vec<_> = if self.native.0 == "edit" && native_args["files"].is_array() {
                native_args["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|f| f["path"].as_str())
                    .collect()
            } else {
                native_args["path"].as_str().into_iter().collect()
            };
            let pending: Vec<_> = if matches!(self.native.0, "read" | "write" | "edit") {
                let mut book = self
                    .native
                    .1
                    .lock()
                    .map_err(|_| ExecutionError::Denied("read receipt lock failed".into()))?;
                paths
                    .iter()
                    .map(|path| {
                        let key = receipt_key(environment, path);
                        let (receipts, event) = book.begin_mutation(&key);
                        (key, event, receipts)
                    })
                    .collect()
            } else {
                vec![]
            };
            let result = self
                .runtime
                .call(json!({"action":"format","text":output}), &cancel)
                .await
                .map_err(ExecutionError::Failed)?;
            if result["truncated"] == false {
                let mut book = self
                    .native
                    .1
                    .lock()
                    .map_err(|_| ExecutionError::Denied("read receipt lock failed".into()))?;
                for (key, event, receipts) in &pending {
                    book.restore(key, receipts, *event);
                }
            }
            return result["text"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| ExecutionError::Failed("Invalid Spore formatter result.".into()));
        }
        if self.native.0 == "edit" && native_args.get("files").is_some() {
            return Err(ExecutionError::Denied(
                "spore-slim edit supports one path. Use spore-regular for files[].".into(),
            ));
        }
        let output_pi = self.composition.source("tool_output") == Source::Pi;
        if self.native.0 == "read" && output_pi {
            return self.read_pi(&native_args, environment, cancel).await;
        }
        let path = native_args["path"].as_str().unwrap_or_default();
        let key = receipt_key(environment, path);
        let mut args = native_args.clone();
        if self.native.0 == "bash" {
            args["reduce_output"] = json!(false);
        }
        let capture = ShellCapture {
            inner: environment,
            output: Mutex::new(None),
        };
        let output = self.native.execute(args, &capture, cancel).await?;
        let capture_line = output
            .lines()
            .find(|line| line.starts_with("Private raw capture: "))
            .map(str::to_owned);
        if self.native.0 == "write" {
            let content = native_args["content"].as_str().unwrap_or_default();
            self.record_written_content(&key, content);
        }
        if !output_pi {
            return Ok(output);
        }
        if matches!(self.native.0, "write" | "edit") {
            if self.native.0 == "edit" {
                // Hidden host post-edit previews must not grant edit rights.
                self.native
                    .1
                    .lock()
                    .map_err(|_| ExecutionError::Denied("receipt lock failed".into()))?
                    .begin_mutation(&key);
            }
            return Ok(format!(
                "Successfully {} {}",
                if self.native.0 == "write" {
                    "wrote to"
                } else {
                    "replaced text in"
                },
                path
            ));
        }
        let captured = capture
            .output
            .into_inner()
            .map_err(|_| ExecutionError::Failed("shell result unavailable".into()))?
            .ok_or_else(|| {
                ExecutionError::Failed("Spore shell produced no execution result.".into())
            })?;
        let plain = format!("{}{}", captured.stdout, captured.stderr);
        let (mut text, truncated) = spore_agent::native::pi::truncate(&plain, true);
        if truncated {
            // Shell may have issued read receipts before the Pi output cap.
            // Conservatively revoke them rather than authorize invisible text.
            self.native.reset_session();
            text.push_str("\n[Spore output limit reached. The host retains the full capture. Reread a smaller range before editing.]");
        }
        if let Some(line) = capture_line {
            text.push('\n');
            text.push_str(&line);
        }
        Ok(text)
    }
}
