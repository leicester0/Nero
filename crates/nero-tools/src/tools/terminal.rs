//! Terminal tools: terminal command execution and process management

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use nero_core::{
    tool_schema, CommandOutput, JsonSchema, TerminalBackend, ToolError, ToolHandler, ToolSchema,
};

use crate::approval::{ApprovalDecision, ApprovalManager};

// ---------------------------------------------------------------------------
// TerminalHandler
// ---------------------------------------------------------------------------

/// Tool for executing terminal commands via an injected backend.
pub struct TerminalHandler {
    backend: std::sync::Arc<dyn TerminalBackend>,
    approval: ApprovalManager,
    confirmation: Option<TerminalConfirmation>,
}

/// Exact, normalized invocation received by a trusted host confirmation frontend.
/// Model-provided JSON never constructs or replaces a confirmation callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalInvocation<'a> {
    pub command: &'a str,
    pub timeout: Option<u64>,
    pub workdir: Option<&'a str>,
    pub background: bool,
    pub pty: bool,
}

pub type TerminalConfirmation =
    std::sync::Arc<dyn for<'a> Fn(&TerminalInvocation<'a>) -> bool + Send + Sync>;

impl TerminalHandler {
    pub fn new(backend: std::sync::Arc<dyn TerminalBackend>) -> Self {
        Self {
            backend,
            approval: ApprovalManager::new(),
            confirmation: None,
        }
    }

    /// Install a trusted host callback. The callback must obtain authorization
    /// for this exact invocation rather than relying on model-supplied arguments.
    /// Without a callback, commands classified as requiring confirmation are refused.
    pub fn with_confirmation_callback(mut self, callback: TerminalConfirmation) -> Self {
        self.confirmation = Some(callback);
        self
    }
}

#[async_trait]
impl ToolHandler for TerminalHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let command = params
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'command' parameter".into()))?;

        let timeout = params.get("timeout").and_then(|v| v.as_u64());

        let workdir = params.get("workdir").and_then(|v| v.as_str());

        let background = params
            .get("background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let pty = params.get("pty").and_then(|v| v.as_bool()).unwrap_or(false);

        let invocation = TerminalInvocation {
            command,
            timeout,
            workdir,
            background,
            pty,
        };

        match self.approval.check_approval(command) {
            ApprovalDecision::Denied => {
                return Err(ToolError::ExecutionFailed(
                    "Command denied by security policy".into(),
                ));
            }
            ApprovalDecision::RequiresConfirmation => {
                if !self
                    .confirmation
                    .as_ref()
                    .is_some_and(|confirm| confirm(&invocation))
                {
                    return Err(ToolError::ExecutionFailed(
                        "Approval required; no trusted approval was received. Tool was not run."
                            .into(),
                    ));
                }
            }
            ApprovalDecision::Approved => {}
        }

        match self
            .backend
            .execute_command(command, timeout, workdir, background, pty)
            .await
        {
            Ok(output) => Ok(format_command_output(&output)),
            Err(e) => Err(ToolError::ExecutionFailed(e.to_string())),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "command".into(),
            json!({
                "type": "string",
                "description": "The command to execute"
            }),
        );
        props.insert(
            "timeout".into(),
            json!({
                "type": "integer",
                "description": "Timeout in milliseconds (default: 30000)"
            }),
        );
        props.insert(
            "workdir".into(),
            json!({
                "type": "string",
                "description": "Working directory for the command"
            }),
        );
        props.insert(
            "background".into(),
            json!({
                "type": "boolean",
                "description": "Run command in background (default: false)",
                "default": false
            }),
        );
        props.insert(
            "pty".into(),
            json!({
                "type": "boolean",
                "description": "Run command in PTY mode for interactive programs (default: false)",
                "default": false
            }),
        );

        tool_schema(
            "terminal",
            "Execute a terminal command. Returns stdout, stderr, and exit code.",
            JsonSchema::object(props, vec!["command".into()]),
        )
    }
}

/// Format command output for display.
fn format_command_output(output: &CommandOutput) -> String {
    let mut result = String::new();
    if !output.stdout.is_empty() {
        result.push_str(&output.stdout);
    }
    if !output.stderr.is_empty() {
        if !result.is_empty() {
            result.push_str("\n--- STDERR ---\n");
        }
        result.push_str(&output.stderr);
    }
    if output.exit_code != 0 {
        result.push_str(&format!("\n[exit code: {}]", output.exit_code));
    }
    if result.is_empty() {
        result = format!("[exit code: {}]", output.exit_code);
    }
    result
}

// ---------------------------------------------------------------------------
// ProcessHandler
// ---------------------------------------------------------------------------

/// Backend trait for process management operations.
#[async_trait]
pub trait ProcessBackend: Send + Sync {
    /// List all background processes.
    async fn list_processes(&self) -> Result<String, ToolError>;
    /// Poll a process for output (non-blocking).
    async fn poll_process(&self, pid: &str) -> Result<String, ToolError>;
    /// Wait for a process to complete and return its full output.
    async fn wait_process(&self, pid: &str, timeout: Option<u64>) -> Result<String, ToolError>;
    /// Kill a background process.
    async fn kill_process(&self, pid: &str) -> Result<String, ToolError>;
    /// Write stdin to a running process.
    async fn write_stdin(&self, pid: &str, data: &str) -> Result<String, ToolError>;
    /// Submit input to a process and get output.
    async fn submit_process(&self, pid: &str, input: &str) -> Result<String, ToolError>;
    /// Close stdin of a process.
    async fn close_process(&self, pid: &str) -> Result<String, ToolError>;
}

/// Tool for managing background processes.
pub struct ProcessHandler {
    backend: std::sync::Arc<dyn ProcessBackend>,
}

impl ProcessHandler {
    pub fn new(backend: std::sync::Arc<dyn ProcessBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for ProcessHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'action' parameter".into()))?;

        match action {
            "list" => self.backend.list_processes().await,
            "poll" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                self.backend.poll_process(pid).await
            }
            "wait" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                let timeout = params.get("timeout").and_then(|v| v.as_u64());
                self.backend.wait_process(pid, timeout).await
            }
            "kill" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                self.backend.kill_process(pid).await
            }
            "write" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                let data = params
                    .get("data")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'data' parameter".into()))?;
                self.backend.write_stdin(pid, data).await
            }
            "submit" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                let input = params
                    .get("input")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'input' parameter".into()))?;
                self.backend.submit_process(pid, input).await
            }
            "close" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                self.backend.close_process(pid).await
            }
            other => Err(ToolError::InvalidParams(format!(
                "Unknown action: {}",
                other
            ))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "action".into(),
            json!({
                "type": "string",
                "description": "Action to perform: list, poll, wait, kill, write, submit, close",
                "enum": ["list", "poll", "wait", "kill", "write", "submit", "close"]
            }),
        );
        props.insert(
            "pid".into(),
            json!({
                "type": "string",
                "description": "Process ID (required for all actions except 'list')"
            }),
        );
        props.insert(
            "timeout".into(),
            json!({
                "type": "integer",
                "description": "Timeout in milliseconds for 'wait' action"
            }),
        );
        props.insert(
            "data".into(),
            json!({
                "type": "string",
                "description": "Data to write to process stdin (for 'write' action)"
            }),
        );
        props.insert(
            "input".into(),
            json!({
                "type": "string",
                "description": "Input to submit to the process (for 'submit' action)"
            }),
        );

        tool_schema(
            "process",
            "Manage background processes: list, poll output, wait for completion, kill, write to stdin, or close.",
            JsonSchema::object(props, vec!["action".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nero_core::AgentError;

    #[derive(Default)]
    struct MockBackend {
        executions: std::sync::atomic::AtomicUsize,
    }
    impl MockBackend {
        fn executions(&self) -> usize {
            self.executions.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
    #[async_trait]
    impl TerminalBackend for MockBackend {
        async fn execute_command(
            &self,
            cmd: &str,
            _timeout: Option<u64>,
            _workdir: Option<&str>,
            _bg: bool,
            _pty: bool,
        ) -> Result<CommandOutput, AgentError> {
            self.executions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(CommandOutput {
                exit_code: 0,
                stdout: format!("output of: {}", cmd),
                stderr: String::new(),
            })
        }
        async fn read_file(
            &self,
            _path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, AgentError> {
            Ok(String::new())
        }
        async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
            Ok(())
        }
        async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
            Ok(true)
        }
    }

    #[tokio::test]
    async fn test_terminal_handler_schema() {
        let handler = TerminalHandler::new(std::sync::Arc::new(MockBackend::default()));
        let schema = handler.schema();
        assert_eq!(schema.name, "terminal");
    }

    #[tokio::test]
    async fn test_terminal_handler_execute() {
        let handler = TerminalHandler::new(std::sync::Arc::new(MockBackend::default()));
        let result = handler
            .execute(json!({"command": "echo hello"}))
            .await
            .unwrap();
        assert!(result.contains("echo hello"));
    }

    #[tokio::test]
    async fn classified_confirmation_fails_closed_and_does_not_echo_raw_command() {
        let backend = std::sync::Arc::new(MockBackend::default());
        let handler = TerminalHandler::new(backend.clone());
        let result = handler
            .execute(json!({
                "command": "sudo echo synthetic-private-marker",
                "approved": true,
                "confirmation": true,
                "yolo": true
            }))
            .await
            .unwrap_err()
            .to_string();
        assert!(result.contains("Approval required"));
        assert!(!result.contains("synthetic-private-marker"));
        assert_eq!(backend.executions(), 0);
    }

    #[tokio::test]
    async fn trusted_callback_must_approve_exact_invocation() {
        let backend = std::sync::Arc::new(MockBackend::default());
        let handler = TerminalHandler::new(backend.clone()).with_confirmation_callback(
            std::sync::Arc::new(|request| {
                *request
                    == TerminalInvocation {
                        command: "sudo echo synthetic",
                        timeout: Some(25),
                        workdir: Some("/synthetic"),
                        background: false,
                        pty: false,
                    }
            }),
        );
        let exact = json!({"command":"sudo echo synthetic","timeout":25,"workdir":"/synthetic"});
        assert!(handler.execute(exact.clone()).await.is_ok());
        assert_eq!(backend.executions(), 1);

        for (key, value) in [
            ("command", json!("sudo echo different")),
            ("timeout", json!(26)),
            ("workdir", json!("/other")),
            ("background", json!(true)),
            ("pty", json!(true)),
        ] {
            let mut changed =
                json!({"command":"sudo echo synthetic","timeout":25,"workdir":"/synthetic"});
            changed[key] = value;
            changed["approved"] = json!(true);
            assert!(handler
                .execute(changed)
                .await
                .unwrap_err()
                .to_string()
                .contains("Approval required"));
        }
        assert_eq!(backend.executions(), 1);
    }

    #[tokio::test]
    async fn explicit_denial_cannot_be_overridden_by_host_callback() {
        let backend = std::sync::Arc::new(MockBackend::default());
        let handler = TerminalHandler::new(backend.clone()).with_confirmation_callback(
            std::sync::Arc::new(|_| panic!("denied invocation must not reach callback")),
        );
        let result = handler
            .execute(json!({"command":"rm -rf /synthetic-private-marker"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(result.contains("denied"));
        assert!(!result.contains("synthetic-private-marker"));
        assert_eq!(backend.executions(), 0);
    }

    #[test]
    fn test_format_command_output() {
        let output = CommandOutput {
            exit_code: 0,
            stdout: "hello".to_string(),
            stderr: String::new(),
        };
        assert_eq!(format_command_output(&output), "hello");

        let output_with_stderr = CommandOutput {
            exit_code: 1,
            stdout: "out".to_string(),
            stderr: "err".to_string(),
        };
        let formatted = format_command_output(&output_with_stderr);
        assert!(formatted.contains("out"));
        assert!(formatted.contains("err"));
        assert!(formatted.contains("exit code: 1"));
    }
}
