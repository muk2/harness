//! The `swarm.spawn` tool: fan out sub-agents.
//!
//! This source only *advertises* the tool to the model. The fan-out itself is executed
//! in [`crate::runtime`] — it has to create and drive child sessions, which a plain
//! [`ToolSource`] (no `Runtime` handle) can't do — so [`SwarmTools::call`] is never
//! routed to; the runtime intercepts `swarm.spawn` before dispatching to the hub.

use super::{ToolOutcome, ToolSource, ToolSpec};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use harness_proto::{ApprovalClass, Reversibility};
use serde_json::{json, Value};

/// Advertises `swarm.spawn`. Stateless.
pub struct SwarmTools;

#[async_trait]
impl ToolSource for SwarmTools {
    fn namespace(&self) -> &str {
        "swarm"
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "swarm.spawn".into(),
            description: "Fan out sub-agents: spawn one child agent per task, run them in \
                          parallel, and get back each child's result. Use it to split \
                          independent subtasks across agents instead of doing them serially."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "One prompt per child agent; each runs independently and in parallel."
                    }
                },
                "required": ["tasks"]
            }),
            // A fan-out spends real tokens and runs the agent recursively, so it is gated
            // like any side-effect (auto-approve / loop mode runs it unattended).
            default_class: ApprovalClass::Approve,
            reversibility: Reversibility::Reversible,
        }]
    }

    async fn call(&self, _local_name: &str, _args: &Value) -> Result<ToolOutcome> {
        // Never reached: the runtime intercepts `swarm.spawn`. Guard against a wiring
        // regression rather than silently mis-running.
        Err(CoreError::Provider(
            "swarm.spawn must be handled by the runtime, not the tool hub".into(),
        ))
    }
}
