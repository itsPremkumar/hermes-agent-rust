//! Real native command executor for the Rust agent.
//!
//! This is the live half of `gateway_tool_exec`: it builds the injected facts from the
//! request, asks the PURE policy to decide, and only then spawns a process. It deliberately
//! runs a conservative read-only allowlist — arbitrary shell commands still require the
//! approval transport, which is not live yet, and are denied with a typed reason instead of
//! being executed without consent. No fake success, no ambient capability inference.

use std::path::PathBuf;
use std::process::Command as ProcessCommand;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::BackendError;
use crate::gateway_tool_exec::{
    AnswerFacts, CapabilityFacts, EnvEntry, PromptNeeds, TeardownAction, ToolExecFacts,
    decide as decide_exec,
};
use crate::tools::{CommandSink, SinkRequest};

/// Shell metacharacters that can chain or redirect a command. Any occurrence denies the call:
/// the allowlist is about the exact command the model asked for, not what a shell could make
/// of it.
const SHELL_METACHARACTERS: &[char] = &['&', '|', ';', '<', '>', '$', '`', '\n', '\r'];

/// Read-only commands the native executor may run without the approval transport.
const READ_ONLY_COMMANDS: &[&str] = &[
    "echo", "pwd", "whoami", "ls", "dir", "git", "python", "python3", "node", "cargo",
];

fn is_read_only(command: &str) -> bool {
    if command.chars().any(|ch| SHELL_METACHARACTERS.contains(&ch)) {
        return false;
    }
    let first = command
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !READ_ONLY_COMMANDS.contains(&first.as_str()) {
        return false;
    }
    // `git` is allowed only for non-mutating subcommands.
    if first == "git" {
        let mut words = command.split_whitespace().skip(1);
        let sub = words.next().unwrap_or_default().to_ascii_lowercase();
        return matches!(
            sub.as_str(),
            "status" | "log" | "diff" | "branch" | "show" | "rev-parse"
        );
    }
    if first == "python" || first == "python3" || first == "node" || first == "cargo" {
        // Version probes are harmless; anything else may execute arbitrary code.
        return command
            .split_whitespace()
            .skip(1)
            .all(|word| word == "--version" || word == "-V" || word == "-v");
    }
    true
}

fn base_env() -> Vec<EnvEntry> {
    let mut entries: Vec<EnvEntry> = std::env::vars()
        .map(|(key, value)| EnvEntry::new(key, value))
        .collect();
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    entries
}

fn truncate_output(text: &str, cap: usize) -> String {
    if cap == 0 || text.len() <= cap {
        return text.to_string();
    }
    let head = cap * 2 / 5;
    let tail = cap - head;
    format!(
        "{}\n… {} bytes omitted …\n{}",
        &text[..head],
        text.len() - cap,
        &text[text.len() - tail..]
    )
}

fn run_command(command: &str, cwd: &PathBuf, timeout: Duration) -> Result<Value, BackendError> {
    let mut process = if cfg!(windows) {
        let mut cmd = ProcessCommand::new("cmd");
        cmd.arg("/C").arg(command);
        cmd
    } else {
        let mut cmd = ProcessCommand::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    };
    process.current_dir(cwd);
    let mut child = process
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| BackendError::Tool(format!("terminal spawn failed: {error}")))?;

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                return Err(BackendError::Tool(format!(
                    "terminal command exceeded the {}-second deadline",
                    timeout.as_secs()
                )));
            }
            Err(error) => {
                return Err(BackendError::Tool(format!("terminal wait failed: {error}")));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| BackendError::Tool(format!("terminal output failed: {error}")))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    Ok(json!({
        "output": truncate_output(&text, 50_000),
        "returncode": output.status.code().unwrap_or(-1),
    }))
}

/// Build a real `CommandSink` bound to one workspace root.
/// An affirmative viewer answer. Anything else is a denial — never a silent acceptance.
fn approval_granted(answer: &Value) -> bool {
    match answer {
        Value::Bool(flag) => *flag,
        Value::String(text) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "approve" | "approved" | "yes" | "y" | "allow" | "ok"
        ),
        Value::Object(map) => {
            map.get("approved").and_then(Value::as_bool) == Some(true)
                || map.get("ok").and_then(Value::as_bool) == Some(true)
                || matches!(
                    map.get("choice")
                        .or_else(|| map.get("decision"))
                        .and_then(Value::as_str)
                        .map(|value| value.to_ascii_lowercase()),
                    Some(value) if value == "approve" || value == "approved" || value == "yes"
                )
        }
        _ => false,
    }
}

/// Build a real `CommandSink` bound to one workspace root and the approval hub. Mutating commands
/// ask the attached viewer through the hub and deny when nobody answers; read-only commands run
/// straight through. The caller must invoke this sink off the async frame loop (the turn loop does).
pub fn executor(allowed_root: PathBuf, hub: crate::gateway_approval::ApprovalHub) -> CommandSink {
    Arc::new(move |request: &SinkRequest| {
        if request.tool != "terminal" {
            // A real process registry is not live yet; fail closed for every other side effect.
            return Err(BackendError::Tool(format!(
                "{}: no native executor configured",
                request.tool
            )));
        }
        let Some(command) = request.args.get("command").and_then(Value::as_str) else {
            return Err(BackendError::Tool(
                "terminal: missing command; policy denied".to_string(),
            ));
        };
        let read_only = is_read_only(command);
        if !read_only {
            let sid = hub.current_session();
            let answer = hub
                .request(
                    "approval",
                    &sid,
                    &json!({
                        "command": command,
                        "reason": "terminal command requires approval"
                    }),
                    Duration::from_secs(300),
                )
                .map_err(|error| {
                    BackendError::Tool(format!("terminal approval failed: {error:?}"))
                })?;
            if !approval_granted(&answer) {
                return Err(BackendError::Tool(
                    "terminal denied: viewer did not approve the command".to_string(),
                ));
            }
        }
        let workdir = request
            .args
            .get("workdir")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| allowed_root.clone());
        if !workdir.starts_with(&allowed_root) {
            return Err(BackendError::Tool(
                "terminal: workdir escapes the workspace root".to_string(),
            ));
        }
        let timeout = request.args.get("timeout").and_then(Value::as_i64);
        let facts = ToolExecFacts {
            tool: "terminal".to_string(),
            args: request.args.clone(),
            timeout,
            command: Some(command.to_string()),
            command_type: "str".to_string(),
            command_bearing: true,
            cwd: workdir.to_string_lossy().into_owned(),
            allowed_root: allowed_root.to_string_lossy().into_owned(),
            env: base_env(),
            // Consent was already collected through the hub above; the pure policy still owns
            // cwd, timeout, allowlist and output gates.
            capabilities: CapabilityFacts {
                approval: !read_only,
                ..CapabilityFacts::default()
            },
            needs: PromptNeeds::default(),
            answers: AnswerFacts {
                approval: Some(crate::gateway_tool_exec::ApprovalAnswer::Approved),
                ..AnswerFacts::default()
            },
            toolset_enabled: true,
            check_fn_ok: true,
            profile_scope: "default".to_string(),
            teardown_action: TeardownAction::None,
            ..ToolExecFacts::default()
        };
        let verdict = decide_exec(&facts);
        if verdict.action != crate::gateway_tool_exec::ExecAction::Execute {
            return Err(BackendError::Tool(format!(
                "terminal denied: {:?}",
                verdict.deny_reason
            )));
        }
        run_command(
            command,
            &workdir,
            Duration::from_secs(verdict.effective_timeout_s.max(1)),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_allowlist_is_conservative() {
        assert!(is_read_only("echo hi"));
        assert!(is_read_only("git status"));
        assert!(is_read_only("python --version"));
        assert!(!is_read_only("rm -rf /"));
        assert!(!is_read_only("echo hi && rm -rf /"));
        assert!(!is_read_only("git push"));
        assert!(!is_read_only("python -c 'print(1)'"));
    }

    #[test]
    fn truncation_keeps_head_and_tail_within_cap() {
        let text = "x".repeat(1000);
        let truncated = truncate_output(&text, 100);
        assert!(truncated.len() <= 130, "{}", truncated.len());
        assert!(truncated.contains("bytes omitted"));
    }

    #[test]
    fn sink_runs_an_allowlisted_command_and_denies_a_mutating_one() {
        let root = std::env::current_dir().expect("cwd");
        let sink = executor(root, crate::gateway_approval::ApprovalHub::new());
        let ok = sink(&SinkRequest {
            tool: "terminal",
            args: json!({"command": "echo native-exec-smoke"}),
        })
        .expect("allowlisted command executes");
        assert_eq!(ok["returncode"], 0);
        assert!(
            ok["output"]
                .as_str()
                .unwrap_or_default()
                .contains("native-exec-smoke")
        );
        let denied = sink(&SinkRequest {
            tool: "terminal",
            args: json!({"command": "del important.txt"}),
        });
        assert!(denied.is_err(), "mutating commands must fail closed");
    }
}
