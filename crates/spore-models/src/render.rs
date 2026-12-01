//! Client-facing response and stream rendering for the three supported wire shapes.
//!
//! The proxy adapter and any future local client use this one renderer. The
//! output shapes match the provider shapes that `http` parses.
use crate::Reply;
use crate::Usage;
use serde_json::{Value, json};

/// Wire shape of one rendered reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    /// OpenAI Chat Completions.
    Chat,
    /// OpenAI Responses.
    Responses,
    /// Anthropic Messages.
    Messages,
}

fn openai_usage(usage: &Usage, responses: bool) -> Value {
    if responses {
        json!({"input_tokens": usage.prompt_tokens(), "output_tokens":usage.output_tokens,
            "total_tokens":usage.prompt_tokens().saturating_add(usage.output_tokens),
            "input_tokens_details":{"cached_tokens":usage.cache_read_tokens}, "output_tokens_details":{"reasoning_tokens":0}})
    } else {
        json!({"prompt_tokens":usage.prompt_tokens(), "completion_tokens":usage.output_tokens,
            "total_tokens":usage.prompt_tokens().saturating_add(usage.output_tokens), "prompt_tokens_details":{"cached_tokens":usage.cache_read_tokens}})
    }
}

fn anthropic_usage(usage: &Usage) -> Value {
    json!({"input_tokens": usage.input_tokens, "output_tokens":usage.output_tokens,
        "cache_read_input_tokens":usage.cache_read_tokens, "cache_creation_input_tokens":usage.cache_write_tokens})
}

fn reason(reply: &Reply, anthropic: bool) -> &'static str {
    if reply.truncated {
        if anthropic { "max_tokens" } else { "length" }
    } else if !reply.tool_calls.is_empty() {
        if anthropic { "tool_use" } else { "tool_calls" }
    } else if anthropic {
        "end_turn"
    } else {
        "stop"
    }
}

fn output_items(reply: &Reply, id: &str) -> Vec<Value> {
    let mut output = vec![];
    if !reply.text.is_empty() {
        output.push(json!({"id":format!("msg_{id}"), "type":"message", "status":"completed", "role":"assistant",
            "content":[{"type":"output_text", "text":reply.text, "annotations":[]}]}));
    }
    for (index, call) in reply.tool_calls.iter().enumerate() {
        output.push(json!({"id":format!("fc_{id}_{index}"), "type":"function_call", "status":"completed", "call_id":call.id, "name":call.name, "arguments":call.arguments.to_string()}));
    }
    output
}

/// Render one reply in the selected wire shape.
pub fn reply(wire: Wire, reply: &Reply, model: &str, id: &str, created: u64) -> Value {
    match wire {
        Wire::Chat => json!({"id":id, "object":"chat.completion", "created":created, "model":model,
            "choices":[{"index":0, "message":{"role":"assistant", "content":if reply.text.is_empty() && !reply.tool_calls.is_empty() {Value::Null} else {json!(reply.text)},
                "tool_calls":reply.tool_calls.iter().map(|c| json!({"id":c.id, "type":"function", "function":{"name":c.name,"arguments":c.arguments.to_string()}})).collect::<Vec<_>>()}, "finish_reason":reason(reply, false)}], "usage":openai_usage(&reply.usage, false)}),
        Wire::Responses => {
            json!({"id":id, "object":"response", "created_at":created, "model":model, "status":if reply.truncated {"incomplete"} else {"completed"}, "error":null,
            "incomplete_details":if reply.truncated {json!({"reason":"max_output_tokens"})} else {Value::Null}, "output":output_items(reply,id), "usage":openai_usage(&reply.usage, true)})
        }
        Wire::Messages => {
            let mut content = vec![];
            if !reply.text.is_empty() {
                content.push(json!({"type":"text", "text":reply.text}));
            }
            for call in &reply.tool_calls {
                content.push(json!({"type":"tool_use", "id":call.id, "name":call.name, "input":call.arguments}));
            }
            json!({"id":id,"type":"message","role":"assistant","model":model,"content":content,"stop_reason":reason(reply,true),"stop_sequence":null,"usage":anthropic_usage(&reply.usage)})
        }
    }
}

/// Server-sent event renderer for one streamed reply.
pub struct Stream {
    wire: Wire,
    id: String,
    model: String,
    created: u64,
    sequence: u64,
    text: String,
    include_usage: bool,
}

impl Stream {
    /// Build a renderer. `include_usage` adds the Chat Completions usage chunk.
    pub fn new(wire: Wire, id: String, model: String, created: u64, include_usage: bool) -> Self {
        Self {
            wire,
            id,
            model,
            created,
            sequence: 0,
            text: String::new(),
            include_usage,
        }
    }
    fn event(&mut self, name: &str, mut value: Value) -> String {
        if self.wire == Wire::Responses {
            value["sequence_number"] = json!(self.sequence);
            self.sequence += 1;
        }
        if self.wire == Wire::Chat {
            format!("data: {value}\n\n")
        } else {
            format!("event: {name}\ndata: {value}\n\n")
        }
    }
    fn chunk(&mut self, delta: Value, finish: Value) -> String {
        self.event("", json!({"id":self.id, "object":"chat.completion.chunk", "created":self.created, "model":self.model, "choices":[{"index":0,"delta":delta,"finish_reason":finish}]}))
    }
    /// Emit the opening events for this stream.
    pub fn start(&mut self) -> String {
        match self.wire {
            Wire::Chat => self.chunk(json!({"role":"assistant","content":""}), Value::Null),
            Wire::Responses => {
                let mut value = reply(
                    self.wire,
                    &Reply::default(),
                    &self.model,
                    &self.id,
                    self.created,
                );
                value["status"] = json!("in_progress");
                value["usage"] = Value::Null;
                let first = self.event(
                    "response.created",
                    json!({"type":"response.created","response":value}),
                );
                first
                    + &self.event(
                        "response.in_progress",
                        json!({"type":"response.in_progress","response":value}),
                    )
            }
            Wire::Messages => {
                let mut message = reply(
                    self.wire,
                    &Reply::default(),
                    &self.model,
                    &self.id,
                    self.created,
                );
                message["stop_reason"] = Value::Null;
                self.event(
                    "message_start",
                    json!({"type":"message_start", "message":message}),
                )
            }
        }
    }
    /// Append one text delta. Returns the events for that delta.
    pub fn text(&mut self, delta: &str) -> Result<String, &'static str> {
        if self.text.len().saturating_add(delta.len()) > 8 * 1024 * 1024 {
            return Err("Provider output exceeds the size limit");
        }
        if delta.is_empty() {
            return Ok(String::new());
        }
        let first = self.text.is_empty();
        self.text.push_str(delta);
        Ok(match self.wire {
            Wire::Chat => self.chunk(json!({"content":delta}), Value::Null),
            Wire::Messages => {
                let prefix = if first {
                    self.event("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}))
                } else {
                    String::new()
                };
                prefix + &self.event("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":delta}}))
            }
            Wire::Responses => {
                let item = format!("msg_{}", self.id);
                let mut prefix = String::new();
                if first {
                    prefix += &self.event("response.output_item.added", json!({"type":"response.output_item.added","output_index":0,"item":{"id":item,"type":"message","role":"assistant","status":"in_progress","content":[]}}));
                    prefix += &self.event("response.content_part.added", json!({"type":"response.content_part.added","item_id":item,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}));
                }
                prefix + &self.event("response.output_text.delta", json!({"type":"response.output_text.delta","item_id":item,"output_index":0,"content_index":0,"delta":delta}))
            }
        })
    }
    /// Emit the closing events for this stream.
    pub fn finish(&mut self, reply: &Reply) -> Result<String, &'static str> {
        let remaining = reply
            .text
            .strip_prefix(&self.text)
            .ok_or("Provider output changed during streaming")?
            .to_string();
        let mut output = self.text(&remaining)?;
        match self.wire {
            Wire::Chat => self.finish_chat(&mut output, reply),
            Wire::Messages => self.finish_messages(&mut output, reply),
            Wire::Responses => self.finish_responses(&mut output, reply),
        }
        Ok(output)
    }
    fn finish_chat(&mut self, output: &mut String, reply: &Reply) {
        for (index, call) in reply.tool_calls.iter().enumerate() {
            *output += &self.chunk(json!({"tool_calls":[{"index":index,"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments.to_string()}}]}), Value::Null);
        }
        *output += &self.chunk(json!({}), json!(reason(reply, false)));
        if self.include_usage {
            *output += &self.event("", json!({"id":self.id,"object":"chat.completion.chunk","created":self.created,"model":self.model,"choices":[],"usage":openai_usage(&reply.usage,false)}));
        }
        *output += "data: [DONE]\n\n";
    }
    fn finish_messages(&mut self, output: &mut String, reply: &Reply) {
        let mut index = 0;
        if !self.text.is_empty() {
            *output += &self.event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":index}),
            );
            index += 1;
        }
        for call in &reply.tool_calls {
            *output += &self.event("content_block_start", json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":call.id,"name":call.name,"input":{}}}));
            *output += &self.event("content_block_delta", json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":call.arguments.to_string()}}));
            *output += &self.event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":index}),
            );
            index += 1;
        }
        *output += &self.event("message_delta", json!({"type":"message_delta","delta":{"stop_reason":reason(reply,true),"stop_sequence":null},"usage":anthropic_usage(&reply.usage)}));
        *output += &self.event("message_stop", json!({"type":"message_stop"}));
    }
    fn finish_responses(&mut self, output: &mut String, reply: &Reply) {
        let items = output_items(reply, &self.id);
        for (index, item) in items.iter().enumerate() {
            if item["type"] == "message" {
                *output += &self.event("response.output_text.done", json!({"type":"response.output_text.done","item_id":item["id"],"output_index":index,"content_index":0,"text":self.text}));
                *output += &self.event("response.content_part.done", json!({"type":"response.content_part.done","item_id":item["id"],"output_index":index,"content_index":0,"part":item["content"][0]}));
            } else {
                let mut start = item.clone();
                start["status"] = json!("in_progress");
                start["arguments"] = json!("");
                *output += &self.event(
                    "response.output_item.added",
                    json!({"type":"response.output_item.added","output_index":index,"item":start}),
                );
                *output += &self.event("response.function_call_arguments.delta", json!({"type":"response.function_call_arguments.delta","item_id":item["id"],"output_index":index,"delta":item["arguments"]}));
                *output += &self.event("response.function_call_arguments.done", json!({"type":"response.function_call_arguments.done","item_id":item["id"],"output_index":index,"arguments":item["arguments"]}));
            }
            *output += &self.event(
                "response.output_item.done",
                json!({"type":"response.output_item.done","output_index":index,"item":item}),
            );
        }
        let name = if reply.truncated {
            "response.incomplete"
        } else {
            "response.completed"
        };
        *output += &self.event(
            name,
            json!({"type":name,"response":crate::render::reply(self.wire,reply,&self.model,&self.id,self.created)}),
        );
    }
    /// Emit one error event for this stream.
    pub fn error(&mut self, message: &'static str) -> String {
        self.event(
            "error",
            json!({"type":"error","error":{"type":"api_error","message":message}}),
        )
    }
}
