//! Bounded daemon framing, distinct from MCP stdio framing. No socket is opened.
use crate::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::{
    io::{Read, Write},
    time::Instant,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameters {
    pub schema_version: String,
    pub arguments: Box<RawValue>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: String,
    pub method: Tool,
    pub params: Parameters,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    pub data: EngineError,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcReply {
    Success {
        jsonrpc: String,
        id: String,
        result: Value,
    },
    Failure {
        jsonrpc: String,
        id: String,
        error: RpcError,
    },
}

pub fn read_request(reader: &mut impl Read) -> Result<RpcRequest, EngineError> {
    let bad = || EngineError::rejected(ErrorCode::InvalidRequest);
    let mut header = [0; 4];
    reader.read_exact(&mut header).map_err(|_| bad())?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(bad());
    }
    let mut payload = vec![0; length];
    reader.read_exact(&mut payload).map_err(|_| bad())?;
    serde_json::from_slice(&payload).map_err(|_| bad())
}

/// Validate before backend access. The socket layer must also authenticate peers.
pub fn invoke_rpc(
    backend: &mut dyn Backend,
    call: RpcRequest,
    received: Instant,
    now: Instant,
) -> Result<RpcReply, EngineError> {
    crate::validation::id(&call.id)?;
    if call.jsonrpc != "2.0" {
        return Err(EngineError::rejected(ErrorCode::InvalidRequest));
    }
    let result = invoke_json(
        backend,
        call.method,
        call.params.arguments.get().as_bytes(),
        &call.params.schema_version,
        received,
        now,
    );
    Ok(match result {
        Ok(result) => RpcReply::Success {
            jsonrpc: "2.0".into(),
            id: call.id,
            result,
        },
        Err(mut data) => {
            if data.request_id.is_none() {
                data.request_id = Some(call.id.clone());
            }
            let code = match data.code {
                ErrorCode::InvalidRequest | ErrorCode::IncompatibleVersion => -32602,
                _ => -32000,
            };
            RpcReply::Failure {
                jsonrpc: "2.0".into(),
                id: call.id,
                error: RpcError {
                    code,
                    message: "Computer Use request failed.".into(),
                    data,
                },
            }
        }
    })
}

struct BoundedBuffer(Vec<u8>);
impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_FRAME_BYTES.saturating_sub(self.0.len()) {
            return Err(std::io::Error::other("frame exceeds the output limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn write_reply(writer: &mut impl Write, reply: &RpcReply) -> Result<(), EngineError> {
    // A failure here may follow an external effect. Never claim no dispatch.
    let unknown = || {
        let mut error = EngineError::rejected(ErrorCode::OutcomeUnknown);
        error.dispatched = Dispatched::Unknown(Unknown::Outcome);
        error.message = "The reply could not be delivered.".into();
        error.recovery =
            "Observe the target before another attempt. Do not replay input automatically.".into();
        error.request_id = Some(match reply {
            RpcReply::Success { id, .. } => id.clone(),
            RpcReply::Failure { id, error, .. } => {
                error.data.request_id.clone().unwrap_or_else(|| id.clone())
            }
        });
        error
    };
    let mut buffer = BoundedBuffer(Vec::new());
    serde_json::to_writer(&mut buffer, reply).map_err(|_| unknown())?;
    let header = (buffer.0.len() as u32).to_be_bytes();
    writer
        .write_all(&header)
        .and_then(|_| writer.write_all(&buffer.0))
        .map_err(|_| unknown())
}
