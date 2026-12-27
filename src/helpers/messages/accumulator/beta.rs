// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use serde_json::{Map, json};

use super::{
    Apply, MessageAccumulator, MessageEvent, apply_message_delta, block_at, parse_input, set_input,
};
use crate::{
    helpers::internal::json::retype,
    types::beta::messages::{
        BetaContentBlock as Block, BetaContentBlockDelta as Delta, BetaIncompleteContentBlock,
        BetaMessage, BetaMessageStreamEvent,
    },
};

impl MessageEvent for BetaMessageStreamEvent {
    type Message = BetaMessage;
}

impl Apply for BetaMessageStreamEvent {
    const RESOURCE: &str = "beta.messages";

    fn apply(&self, to: &mut MessageAccumulator<Self>) -> Option<()> {
        if let Self::MessageStart(event) = self {
            *to = MessageAccumulator::new();
            to.message = Some(event.message.clone());
        }
        let Some(message) = &mut to.message else {
            return Some(());
        };
        match self {
            Self::ContentBlockStart(event) => {
                let block = retype(&event.content_block);
                // Another model continues the reply.
                if let Block::Fallback(block) = &block {
                    message.model.clone_from(&block.to.model);
                }
                if let Some(incomplete) = &mut message.incomplete_content {
                    incomplete.clear();
                }
                message.content.push(block);
            }
            Self::ContentBlockDelta(event) => {
                match (block_at(&mut message.content, event.index)?, &event.delta) {
                    (Block::Text(block), Delta::Text(delta)) => block.text.push_str(&delta.text),
                    (Block::Text(block), Delta::Citations(delta)) => {
                        let citations = block.citations.get_or_insert_default();
                        citations.push(retype(&delta.citation));
                    }
                    (Block::Thinking(block), Delta::Thinking(delta)) => {
                        block.thinking.push_str(&delta.thinking);
                    }
                    (Block::Thinking(block), Delta::Signature(delta)) => {
                        block.signature.clone_from(&delta.signature);
                    }
                    (Block::Compaction(block), Delta::Compaction(delta)) => {
                        block.content.clone_from(&delta.content);
                        block.encrypted_content.clone_from(&delta.encrypted_content);
                    }
                    (_, Delta::InputJson(delta)) => {
                        let input = to.inputs.entry(event.index).or_default();
                        input.push_str(&delta.partial_json);
                    }
                    _ => {}
                }
            }
            Self::ContentBlockStop(event) if event.incomplete == Some(true) => {
                let block = block_at(&mut message.content, event.index)?;
                let json = to.inputs.remove(&event.index).unwrap_or_default();
                message.incomplete_content = Some(Vec::from_iter(to_incomplete(block, &json)));
                message.content.remove(usize::try_from(event.index).ok()?);
            }
            Self::ContentBlockStop(event) => {
                let block = block_at(&mut message.content, event.index)?;
                if let Some(json) = to.inputs.remove(&event.index) {
                    set_input(block, parse_input(json, true));
                }
            }
            Self::MessageDelta(event) => {
                apply_message_delta(message, event, |message| &mut message.content);
            }
            Self::MessageStop(_) => {
                for (index, json) in std::mem::take(&mut to.inputs) {
                    let block = block_at(&mut message.content, index)?;
                    set_input(block, parse_input(json, false));
                }
                to.is_complete = true;
            }
            _ => {}
        }
        Some(())
    }
}

fn to_incomplete(block: &Block, partial_json: &str) -> Option<BetaIncompleteContentBlock> {
    let call = |kind, id| json!({ "type": kind, "tool_use_id": id, "partial_json": partial_json });
    let changes = match block {
        Block::Text(block) => {
            let citations = block.citations.as_ref().filter(|list| !list.is_empty());
            json!({ "type": "incomplete_text", "citations": citations })
        }
        Block::Thinking(_) => json!({ "type": "incomplete_thinking" }),
        Block::ToolUse(block) => {
            let mut changes = call("incomplete_tool_use", &block.id);
            changes["toolset_name"] = json!(block.toolset_name);
            changes
        }
        Block::ServerToolUse(block) => call("incomplete_server_tool_use", &block.id),
        Block::McpToolUse(block) => call("incomplete_mcp_tool_use", &block.id),
        _ => return None,
    };
    let mut fields: Map<_, _> = retype(block);
    fields.retain(|name, _| !matches!(name.as_str(), "id" | "input" | "signature"));
    fields.append(&mut retype(&changes));
    Some(retype(&fields))
}
