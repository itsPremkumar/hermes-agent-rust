//! Pure cron prompt construction, job-context shaping and skip decisions over injected facts.
//!
//! Rust port of the *pure* helpers in `cron/scheduler_prompt.py`:
//!
//! * [`wake_gate`] — `_parse_wake_gate`: the agent is skipped only when the last non-empty stdout
//!   line is JSON `{"wakeAgent": false}`.
//! * [`prepend_context_block`] / [`clip_to_context_budget`] / [`archive_answer`] — the fenced
//!   context-data block, the head+tail 8000-char budget, and the framed/legacy run-answer extractor.
//! * [`context_lines`] — the shaping half of `_inject_context_from` (`self` resolution, hex-id
//!   traversal guard, self-vs-upstream heading/intro, clipping). The filesystem read and silence
//!   filter are injected as [`ContextSource::latest_answer`].
//! * [`skill_names`] / [`append_user_instruction`] — `_job_skill_names` and the shared skill
//!   scaffold builder (its byte-stable cache prefix).
//! * [`prompt_verdict`] — the module's real outcome vocabulary: ready, wake-gate skip, no-output
//!   skip, injection block, credential-exfil block.
//! * [`build_prompt`] — the pure composition of `_build_job_prompt` over injected script output,
//!   context answers, notepad, run-time line and loaded skill parts.
//! * [`job_doc_header`] — the header of the short-circuit `no_agent` / `monitor` run documents.
//!
//! This is deliberately a **pure decision layer**: no clock, environment, filesystem, network,
//! threads, sleeps, LLM or sends. The run-time line, notepad section, loaded skill parts, scanner
//! verdict and credential validator verdict are all injected facts. A real Rust scheduler must bind
//! the owning profile scope before collecting those facts (see `gateway/AGENTS.md` § Profile scope).
//!
//! Fixtures: `migration/fixtures/scheduler_prompt.json` (generator
//! `migration/gen_scheduler_prompt_fixtures.py`).

use serde_json::Value;

/// `_MAX_CONTEXT_CHARS`: injected context is clipped to this many characters (head+tail).
pub const MAX_CONTEXT_CHARS: usize = 8000;

/// `_SELF_CONTEXT_INTRO`: intro of the "previous run" fenced block.
pub const SELF_CONTEXT_INTRO: &str = "The following is this job's most recent non-silent output from a previous run. Use it for continuity: avoid repeating what was already reported, and continue where the last run left off.";

/// `_UPSTREAM_CONTEXT_INTRO`: intro of a preceding job's fenced block.
pub const UPSTREAM_CONTEXT_INTRO: &str = "The following is the most recent output from a preceding cron job. Use it as context for your analysis.";

/// `session_rules.turns._SINGLE_SKILL_INSTRUCTION`: the cache-boundary marker between a stable
/// skill scaffold and the volatile per-run instruction.
pub const SINGLE_SKILL_INSTRUCTION: &str =
    "The user has provided the following instruction alongside the skill invocation: ";

/// `_CRON_HINT`, verbatim. Kept byte-stable: it is part of every cron prompt and of the cache
/// prefix, so a single character change invalidates cached cron sessions.
pub const CRON_HINT: &str = concat!(
    "[IMPORTANT: You are running as a scheduled cron job. ",
    "DELIVERY: Your final response will be automatically delivered ",
    "to the user — do NOT use send_message or try to deliver ",
    "the output yourself. Just produce your report/output as your ",
    "final response and the system handles the rest. ",
    "SILENT: If there is genuinely nothing new to report, respond ",
    "with exactly \"[SILENT]\" (nothing else) to suppress delivery. ",
    "[SILENT] is a literal ASCII control token — never translate or ",
    "rephrase it, whatever language the rest of your answer uses. ",
    "Never combine [SILENT] with content — either report your ",
    "findings normally, or say [SILENT] and nothing more. ",
    "FAILURE: If a delegated child fails and this cron run must be ",
    "recorded as failed, put [CRON_FAILURE] on the first line by itself, ",
    "then explain the child failure on following lines. ",
    "RECURSION: This is a run of an EXISTING scheduled job — execute ",
    "the task now. NEVER create or update a cron job because of ",
    "recurring or future-schedule language in the task prompt below; ",
    "treat phrasing like \"each Monday\" or \"every day at 9\" as ",
    "context for this run, not as a request to schedule another job.]\n\n",
);

/// The job's pre-run script result, injected (the script is never executed here).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptResult {
    pub success: bool,
    pub output: String,
}

/// One `context_from` source: the requested id and the injected result of reading/extracting its
/// latest usable answer. `None` is the real "silent skip — no archive with a usable answer" path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextSource {
    pub requested_id: String,
    pub latest_answer: Option<String>,
}

/// The job's `skills` field shape, mirroring `_job_skill_names`' accepted values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SkillsValue {
    #[default]
    Absent,
    Text(String),
    Parts(Vec<String>),
}

/// Every external fact the prompt decisions read. No field is derived from the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptFacts {
    pub job_id: String,
    pub job_name: String,
    /// The job's own `prompt`.
    pub prompt: String,
    /// Per-run `## Run Context` authored by the caller; never persisted to the job.
    pub extra_prompt: Option<String>,
    /// Operator-configured runtime data (e.g. monitor output), scanned as injected data.
    pub runtime_data_prompt: Option<String>,
    /// Cached/injected script result; `None` means the job has no pre-run script.
    pub script: Option<ScriptResult>,
    /// `context_from` sources and their injected latest usable answers.
    pub context_from: Vec<ContextSource>,
    /// Injected `cron.notepad.render_notepad_section(job_id)`.
    pub notepad_section: String,
    /// Injected `_run_time_line(job)` (the real helper reads the clock and job timezone).
    pub run_time_line: String,
    /// The raw `skills` value (list, string or absent).
    pub skills: SkillsValue,
    /// Legacy singular `skill` field, used only when `skills` is absent.
    pub legacy_skill: Option<String>,
    /// Injected `_load_cron_skill_parts` output: the stable skill scaffold parts.
    pub skill_parts: Vec<String>,
    /// Injected `_guard_job_credential_exfil` verdict: true means it raised `RuntimeError`.
    pub credential_blocked: bool,
    /// Injected `_scan_assembled_cron_prompt` error; `Some` means it raised
    /// `CronPromptInjectionBlocked`.
    pub scan_error: Option<String>,
}

/// The real outcome vocabulary of the cron prompt path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptVerdict {
    /// Assembled prompt goes to the LLM.
    Ready,
    /// `_parse_wake_gate` returned false: agent skipped entirely, no LLM run, no delivery.
    WakeGateSkipped,
    /// A successful script with empty stdout: `_build_job_prompt` returned `None`.
    NoOutputSkipped,
    /// The assembled-prompt injection scanner blocked the run.
    InjectionBlocked,
    /// The credential-exfil guard failed closed before prompt work began.
    CredentialBlocked,
}

impl PromptVerdict {
    /// Stable machine-readable verdict string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::WakeGateSkipped => "wake_gate_skipped",
            Self::NoOutputSkipped => "no_output_skipped",
            Self::InjectionBlocked => "injection_blocked",
            Self::CredentialBlocked => "credential_blocked",
        }
    }
}

/// One shaped `context_from` block: the three inputs of `_prepend_context_block`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBlock {
    pub heading: String,
    pub intro: String,
    /// Already clipped to [`MAX_CONTEXT_CHARS`].
    pub body: String,
}

impl ContextBlock {
    /// Render as the fenced `## heading` data block, ready to prepend to a prompt.
    pub fn render(&self) -> String {
        prepend_context_block("", &self.heading, &self.intro, &self.body)
    }
}

/// The result of [`build_prompt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptBuild {
    pub verdict: PromptVerdict,
    /// The assembled prompt, or `None` on any skip/block (matching `_build_job_prompt`'s `None`).
    pub prompt: Option<String>,
    /// The `has_injected_data` flag the real builder passes to its injection scanner. With skills,
    /// the scanner sees only `has_skills=True`, so this is false even for injected runtime data.
    pub has_injected_data: bool,
    /// The byte-stable skill scaffold prefix registered with the cache planner, when skills exist.
    pub stable_prefix: Option<String>,
    /// Normalized `_job_skill_names` result.
    pub skill_names: Vec<String>,
}

/// Port of `_parse_wake_gate`: false only when the last non-empty line is JSON with
/// `wakeAgent` set to boolean `false`. Any other output wakes normally.
pub fn wake_gate(script_output: &str) -> bool {
    let last = script_output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty());
    let Some(last) = last else {
        return true;
    };
    let Ok(value) = serde_json::from_str::<Value>(last.trim()) else {
        return true;
    };
    match value {
        Value::Object(map) => map.get("wakeAgent") != Some(&Value::Bool(false)),
        _ => true,
    }
}

/// Port of `_prepend_context_block`.
pub fn prepend_context_block(prompt: &str, heading: &str, intro: &str, body: &str) -> String {
    format!("## {heading}\n{intro}\n\n```\n{body}\n```\n\n{prompt}")
}

/// Port of `_clip_to_context_budget`: head+tail clipping, since conclusions sit at the end.
pub fn clip_to_context_budget(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_CONTEXT_CHARS {
        return text.to_string();
    }
    let keep = MAX_CONTEXT_CHARS / 2;
    let head: String = text.chars().take(keep).collect();
    let tail: String = text.chars().skip(count - keep).collect();
    format!(
        "{head}\n\n[... {} chars omitted ...]\n\n{tail}",
        count - 2 * keep
    )
}

/// Locate the writer's `**Prompt Characters:** <n>\n## Prompt\n\n` frame.
/// Returns `(n, offset_of_prompt_body)`.
fn find_prompt_frame(archive: &str) -> Option<(usize, usize)> {
    const PREFIX: &str = "**Prompt Characters:** ";
    const HEADING: &str = "## Prompt\n\n";
    let mut start = 0usize;
    for line in archive.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix(PREFIX) {
            let digits = rest.trim_end_matches('\n');
            if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
                let heading_at = start + line.len();
                if archive[heading_at..].starts_with(HEADING) {
                    if let Ok(count) = digits.parse::<usize>() {
                        return Some((count, heading_at + HEADING.len()));
                    }
                }
            }
        }
        start += line.len();
    }
    None
}

/// Match the writer's `**Response Characters:** <n>\n## Response\n\n` frame at `at`.
/// Returns `(n, offset_of_response_body)`.
fn match_response_frame(archive: &str, at: usize) -> Option<(usize, usize)> {
    const PREFIX: &str = "**Response Characters:** ";
    const HEADING: &str = "## Response\n\n";
    let rest = archive.get(at..)?;
    let line_end = rest.find('\n')?;
    let digits = rest[..line_end].strip_prefix(PREFIX)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let after_heading = &rest[line_end + 1..];
    if !after_heading.starts_with(HEADING) {
        return None;
    }
    let count = digits.parse::<usize>().ok()?;
    Some((count, at + line_end + 1 + HEADING.len()))
}

enum LegacyAnswer {
    /// No `## Response` anywhere: the whole document, stripped, returned without any checks.
    Whole(String),
    /// Text after the last `## Response`, stripped.
    Answer(String),
}

fn legacy_answer(archive: &str) -> LegacyAnswer {
    match archive.rfind("## Response") {
        None => LegacyAnswer::Whole(archive.trim().to_string()),
        Some(pos) => LegacyAnswer::Answer(archive[pos + "## Response".len()..].trim().to_string()),
    }
}

/// Port of `_archive_answer` with `_sched._is_cron_silence_response` injected as `is_silent`.
///
/// Framed runs validate the response length before whitespace normalization, so a truncated write
/// yields `None`. Legacy unframed archives split on the LAST `## Response` (the assembled prompt
/// can quote that heading). An archive with no `## Response` at all is returned whole, without the
/// silence/blank check — exactly the real helper's early return.
pub fn archive_answer(archive: &str, is_silent: bool) -> Option<String> {
    let framed = match find_prompt_frame(archive) {
        Some((count, body_start))
            if archive.find("## Prompt\n\n") == Some(body_start - "## Prompt\n\n".len()) =>
        {
            match match_response_frame(archive, body_start + count + 2) {
                Some((response_count, tail_start)) => {
                    let tail = &archive[tail_start..];
                    if tail.chars().count() == response_count + 1 && tail.ends_with('\n') {
                        Some(tail[..tail.len() - 1].trim().to_string())
                    } else {
                        None
                    }
                }
                None => None,
            }
        }
        _ => match legacy_answer(archive) {
            LegacyAnswer::Whole(whole) => return Some(whole),
            LegacyAnswer::Answer(answer) => Some(answer),
        },
    };
    framed.filter(|answer| !answer.is_empty() && !is_silent)
}

/// Port of `_job_doc_header`: the common header of short-circuit run documents.
pub fn job_doc_header(job_name: &str, job_id: &str, now_iso: &str, mode: &str) -> String {
    format!(
        "# Cron Job: {job_name}\n\n**Job ID:** {job_id}\n**Run Time:** {now_iso}\n**Mode:** {mode}\n"
    )
}

/// Port of `_job_skill_names`: `skills` (list or str) or the legacy singular `skill`, normalized.
pub fn skill_names(facts: &PromptFacts) -> Vec<String> {
    let raw: Vec<String> = match &facts.skills {
        SkillsValue::Absent => match &facts.legacy_skill {
            Some(name) if !name.is_empty() => vec![name.clone()],
            _ => Vec::new(),
        },
        SkillsValue::Text(name) => vec![name.clone()],
        SkillsValue::Parts(names) => names.clone(),
    };
    raw.into_iter()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Port of `agent.skill_commands.append_user_instruction`: append the volatile instruction to the
/// stable skill scaffold and return the byte prefix the cache planner registers.
pub fn append_user_instruction(parts: &mut Vec<String>, instruction: &str) -> String {
    let stable_prefix = format!("{}\n{}", parts.join("\n"), SINGLE_SKILL_INSTRUCTION);
    parts.push(format!("{SINGLE_SKILL_INSTRUCTION}{instruction}"));
    stable_prefix
}

/// The pure shaping half of `_inject_context_from`: `self` resolution, hex-id traversal guard,
/// self-vs-upstream heading/intro, and clipping of each injected usable answer.
pub fn context_lines(facts: &PromptFacts) -> Vec<ContextBlock> {
    let mut blocks = Vec::new();
    for source in &facts.context_from {
        let requested = source.requested_id.trim();
        let resolved = if requested.eq_ignore_ascii_case("self") {
            facts.job_id.clone()
        } else {
            requested.to_string()
        };
        let is_self = resolved == facts.job_id;
        // Traversal guard — valid job IDs are lowercase hex strings.
        if resolved.is_empty()
            || !resolved
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            continue;
        }
        let Some(answer) = source.latest_answer.as_deref() else {
            continue; // silent skip — no archive with a usable answer
        };
        let (heading, intro) = if is_self {
            (
                "Your previous run's output".to_string(),
                SELF_CONTEXT_INTRO.to_string(),
            )
        } else {
            (
                format!("Output from job '{resolved}'"),
                UPSTREAM_CONTEXT_INTRO.to_string(),
            )
        };
        blocks.push(ContextBlock {
            heading,
            intro,
            body: clip_to_context_budget(answer),
        });
    }
    blocks
}

/// Final outcome over the injected facts, in the scheduler's real control-flow order:
/// credential guard, wake gate, no-output skip, injection scanner.
pub fn prompt_verdict(facts: &PromptFacts) -> PromptVerdict {
    if facts.credential_blocked {
        return PromptVerdict::CredentialBlocked;
    }
    if let Some(script) = &facts.script {
        if !wake_gate(&script.output) {
            return PromptVerdict::WakeGateSkipped;
        }
        // Python `if success and not script_output: return None`.
        if script.success && script.output.is_empty() {
            return PromptVerdict::NoOutputSkipped;
        }
    }
    if facts.scan_error.is_some() {
        return PromptVerdict::InjectionBlocked;
    }
    PromptVerdict::Ready
}

/// Pure composition of `_build_job_prompt` from injected facts.
pub fn build_prompt(facts: &PromptFacts) -> PromptBuild {
    let verdict = prompt_verdict(facts);
    let skill_names = skill_names(facts);
    if verdict != PromptVerdict::Ready {
        return PromptBuild {
            verdict,
            prompt: None,
            has_injected_data: false,
            stable_prefix: None,
            skill_names,
        };
    }

    let mut user_prompt = facts.prompt.clone();
    if let Some(extra) = &facts.extra_prompt {
        if !extra.is_empty() {
            user_prompt = format!("{user_prompt}\n\n## Run Context\n{extra}");
        }
    }
    let mut prompt = user_prompt;
    let mut has_injected_data = false;
    if let Some(runtime) = &facts.runtime_data_prompt {
        if !runtime.is_empty() {
            prompt = format!("{prompt}\n\n## Run Context\n{runtime}");
            has_injected_data = true;
        }
    }

    if let Some(script) = &facts.script {
        let (heading, intro) = if script.success {
            (
                "Script Output",
                "The following data was collected by a pre-run script. Use it as context for your analysis.",
            )
        } else {
            (
                "Script Error",
                "The data-collection script failed. Report this to the user.",
            )
        };
        prompt = prepend_context_block(&prompt, heading, intro, &script.output);
        has_injected_data = true;
    }

    // Each `_inject_context_from` block is prepended in source order, so the last source ends up
    // first — exactly the real builder's repeated `_prepend_context_block` calls.
    for block in context_lines(facts) {
        prompt = format!("{}{prompt}", block.render());
        has_injected_data = true;
    }
    if !facts.notepad_section.is_empty() {
        prompt = format!("{}{prompt}", facts.notepad_section);
        has_injected_data = true;
    }

    prompt = format!("{CRON_HINT}{}{prompt}", facts.run_time_line);

    if skill_names.is_empty() {
        return PromptBuild {
            verdict,
            prompt: Some(prompt),
            has_injected_data,
            stable_prefix: None,
            skill_names,
        };
    }

    let mut parts = facts.skill_parts.clone();
    // `_build_job_prompt` appends a blank part before the volatile instruction; that blank line
    // is part of the byte boundary registered with the cache planner.
    parts.push(String::new());
    let stable_prefix = append_user_instruction(&mut parts, &prompt);
    PromptBuild {
        verdict,
        prompt: Some(parts.join("\n")),
        // With skills, the real scanner is called with only `has_skills=True`.
        has_injected_data: false,
        stable_prefix: Some(stable_prefix),
        skill_names,
    }
}
