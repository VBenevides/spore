//! Server approval waiters with optional exact, persistent grants. Requests
//! and replies never mint session-wide authority.
#[cfg(test)]
mod tests;
use crate::approval_grants::Grants;
use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_agent::{AgentEvent, ApprovalGate};
use spore_models::ToolCall;
use spore_policy::ExecutionError;
use spore_policy::guard::GuardAsk;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
struct Reply {
    allow: bool,
    remember: bool,
}
struct Pending {
    id: String,
    digest: String,
    reply: oneshot::Sender<Reply>,
}
struct State {
    session: String,
    revision: String,
    generation: u64,
    pending: Option<Pending>,
    grants: Arc<Grants>,
}
#[derive(Clone)]
pub struct Approvals(Arc<Mutex<State>>);
fn denied(message: &str) -> ExecutionError {
    ExecutionError::Denied(message.into())
}
fn grant_digest(tool: &str, scope: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(json!({"tool":tool,"scope":scope}).to_string().as_bytes())
    )
}
struct Cleanup {
    owner: Approvals,
    id: String,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Ok(mut state) = self.owner.0.lock()
            && state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.id == self.id)
        {
            state.pending.take();
        }
    }
}
impl Approvals {
    pub fn new(session: &str, policy: &Value) -> Self {
        Self::with_grants(session, policy, Arc::new(Grants::disabled()))
    }
    pub fn with_grants(session: &str, policy: &Value, grants: Arc<Grants>) -> Self {
        Self(Arc::new(Mutex::new(State {
            session: session.into(),
            revision: format!("{:x}", Sha256::digest(policy.to_string().as_bytes())),
            generation: 0,
            pending: None,
            grants,
        })))
    }
    pub fn select(&self, session: &str) -> Result<(), ExecutionError> {
        let mut state = self.0.lock().map_err(|_| denied("approval lock failed"))?;
        state.pending.take();
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or_else(|| denied("approval generation exhausted"))?;
        state.session = session.into();
        Ok(())
    }
    pub fn close(&self) -> Result<(), ExecutionError> {
        let mut state = self.0.lock().map_err(|_| denied("approval lock failed"))?;
        state.pending.take();
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or_else(|| denied("approval generation exhausted"))?;
        Ok(())
    }
    /// The session that owns the pending approval. Callers use it to confirm a
    /// session switch without exposing the pending request.
    pub fn session(&self) -> Result<String, ExecutionError> {
        let state = self.0.lock().map_err(|_| denied("approval lock failed"))?;
        Ok(state.session.clone())
    }
    pub fn answer(
        &self,
        session: &str,
        id: &str,
        digest: &str,
        allow: bool,
    ) -> Result<(), ExecutionError> {
        self.answer_remember(session, id, digest, allow, false)
    }
    pub fn answer_remember(
        &self,
        session: &str,
        id: &str,
        digest: &str,
        allow: bool,
        remember: bool,
    ) -> Result<(), ExecutionError> {
        let mut state = self.0.lock().map_err(|_| denied("approval lock failed"))?;
        if state.session != session
            || !state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.id == id && pending.digest == digest)
        {
            return Err(denied("stale or changed approval identity"));
        }
        let pending = state
            .pending
            .take()
            .ok_or_else(|| denied("approval is not pending"))?;
        pending
            .reply
            .send(Reply {
                allow,
                remember: allow && remember,
            })
            .map_err(|_| denied("approval waiter closed"))
    }
    async fn request_inner(
        &self,
        call: &ToolCall,
        context: Option<&GuardAsk>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Value, ExecutionError> {
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        if !call.arguments.is_object()
            || serde_json::to_vec(&call.arguments)
                .map_err(|_| denied("invalid approval arguments"))?
                .len()
                > 16_000
            || call.name.len() > 128
            || call.id.len() > 256
        {
            return Err(denied("approval input exceeds bounds"));
        }
        // Explicit Always allow consent uses the same scoped grants as other tools.
        let key = Grants::key(call);
        if let Some((tool, scope)) = &key {
            let state = self.0.lock().map_err(|_| denied("approval lock failed"))?;
            if state.grants.allows(tool, scope) {
                return Ok(json!({
                    "session": state.session,
                    "digest": grant_digest(tool, scope),
                    "policy_revision": state.revision,
                    "decision": "allow_always",
                }));
            }
        }
        let (risk, reasons, operations, matched_rule) = match context {
            Some(context) => (
                json!(context.risk),
                json!(context.reasons),
                json!(context.operations),
                json!(context.matched_rule),
            ),
            None => (Value::Null, json!([]), json!([]), Value::Null),
        };
        let guard = json!({
            "risk": risk,
            "reasons": reasons,
            "operations": operations,
            "matched_rule": matched_rule,
        });
        let (reply, receiver) = oneshot::channel();
        let id = format!("approval-{:032x}", rand::random::<u128>());
        let request = {
            let mut state = self.0.lock().map_err(|_| denied("approval lock failed"))?;
            if state.pending.is_some() {
                return Err(denied("another approval is pending"));
            }
            let digest = format!(
                "{:x}",
                Sha256::digest(
                    json!({
                        "session": state.session,
                        "generation": state.generation,
                        "policy_revision": state.revision,
                        "id": id,
                        "tool_id": call.id,
                        "name": call.name,
                        "arguments": call.arguments,
                        "guard": guard,
                    })
                    .to_string()
                    .as_bytes()
                )
            );
            state.pending = Some(Pending {
                id: id.clone(),
                digest: digest.clone(),
                reply,
            });
            json!({
                "session": state.session,
                "generation": state.generation,
                "id": id,
                "digest": digest,
                "policy_revision": state.revision,
                "tool_id": call.id,
                "name": call.name,
                "arguments": call.arguments,
                "risk": risk,
                "reasons": reasons,
                "operations": operations,
                "matched_rule": matched_rule,
                "choices": ["deny", "allow_once", "allow_always"],
                "default": "deny",
            })
        };
        let _cleanup = Cleanup {
            owner: self.clone(),
            id: id.clone(),
        };
        tokio::select! {biased; _=cancel.cancelled()=>return Err(ExecutionError::Cancelled), result=tokio::time::timeout(std::time::Duration::from_secs(5),events.send(AgentEvent::ApprovalRequested {request:request.clone()}))=>{result.map_err(|_|denied("approval event consumer stalled"))?.map_err(|_|denied("approval client disconnected"))?;}}
        let reply = tokio::select! {biased; _=cancel.cancelled()=>return Err(ExecutionError::Cancelled), result=receiver=>result.map_err(|_|denied("approval owner closed"))?};
        if !reply.allow {
            return Err(denied("tool call denied by user"));
        }
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let state = self.0.lock().map_err(|_| denied("approval lock failed"))?;
        if request["session"] != state.session
            || request["policy_revision"] != state.revision
            || request["generation"] != state.generation
        {
            return Err(denied("approval context changed"));
        }
        if reply.remember {
            let (tool, scope) = key
                .as_ref()
                .ok_or_else(|| denied("approval grant key unavailable"))?;
            state
                .grants
                .insert(tool, scope)
                .map_err(|_| denied("approval grant could not be persisted"))?;
        }
        let decision = if reply.remember {
            "allow_always"
        } else {
            "allow_once"
        };
        Ok(
            json!({"id":id,"session":state.session,"digest":request["digest"],"policy_revision":state.revision,"decision":decision}),
        )
    }
}
#[async_trait]
impl ApprovalGate for Approvals {
    async fn request(
        &self,
        call: &ToolCall,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Value, ExecutionError> {
        self.request_inner(call, None, events, cancel).await
    }

    async fn request_with_context(
        &self,
        call: &ToolCall,
        context: &GuardAsk,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Value, ExecutionError> {
        self.request_inner(call, Some(context), events, cancel)
            .await
    }
}
