//! Pure decision core for VOICE / TTS / TRANSCRIPTION / WAKE WORD in the gateway backend.
//!
//! Rust port of the pinned facts recorded in `migration/fixtures/gateway_voice.json`
//! (generator: `migration/gen_gateway_voice_fixtures.py`, which reads the real Python
//! sources with `ast`). Every input arrives through [`GatewayVoiceFacts`]; there is no
//! filesystem, microphone, socket, clock, env, config or credential read, no SDK install,
//! no ffmpeg, and no network synthesis or transcription. Credentials are injected
//! *booleans*; verdicts carry no key, token, audio, transcript text or synthesized bytes.
//!
//! The four decisions are:
//!
//! * [`tts_decision`] â€” TTS provider/voice selection, speed clamp, per-request chunk
//!   cap + chunking, voice-bubble eligibility, and fail-closed credential/SDK refusal.
//!   Mirrors `tools/tts_tool.py` + `tools/tts_tool_delivery.py` +
//!   `tools/tts_command_provider.py` + `tools/tts_tool_providers.py`.
//! * [`stt_decision`] â€” STT provider resolution (explicit never silently falls back),
//!   plus format / source-safety / size / duration upload gates. Mirrors
//!   `tools/transcription_{common,audio,chunking,tools}.py`.
//! * [`turn_decision`] â€” voice-vs-text reply routing: `chained` vs `gpt-live`, stop
//!   phrases, Whisper hallucinations, TTS self-capture, /voice scope, global
//!   `voice.auto_tts`, platform carve-outs and per-turn dedup. Mirrors
//!   `tools/voice_mode*.py`, `tools/voice_live.py`, `gateway/run_voice.py` and
//!   `gateway/platforms/base.py`.
//! * [`wake_decision`] â€” wake-word surface/capture/provider resolution, sensitivity
//!   and confirmation-frame clamping, activation streaks with cooldown, dead-mic
//!   detection and the requirements gate. Mirrors `tools/wake_word.py` and
//!   `tools/wake_word_engines.py`.
//!
//! # Reuse, not duplication
//!
//! Two pure cores own adjacent slices and are deliberately NOT re-ported here:
//!
//! * `hermes_backend::voice_route` (from `agent/voice_turn_route.py`) decides which
//!   MODEL/provider a *marked* voice turn binds, its context fit and reasoning shape.
//! * `hermes_config::config_defaults_voice` (from
//!   `hermes_cli/config_defaults_voice.py`) owns the shipped `VOICE_DEFAULTS` block and
//!   record-key normalization.
//!
//! # Config / secret boundary
//!
//! Per `hermes_cli/AGENTS.md`: `.env` holds secrets only; settings live in
//! `config.yaml`; one process serves many profiles. This module never reads either â€”
//! the host injects the already-resolved, profile-scoped settings and credential
//! presence as facts. A verdict names an env var only when a credential is missing;
//! it never carries its value.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// Default TTS provider (`tts_tool.py::DEFAULT_PROVIDER`).
pub const DEFAULT_TTS_PROVIDER: &str = "edge";
/// Unknown-provider input cap (`tts_tool_delivery.py::FALLBACK_MAX_TEXT_LENGTH`).
pub const FALLBACK_MAX_TEXT_LENGTH: usize = 4000;
/// Command-provider cap (`tts_command_provider.py::DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH`).
pub const DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH: usize = 5000;
/// ElevenLabs model used when none is configured.
pub const DEFAULT_ELEVENLABS_MODEL_ID: &str = "eleven_multilingual_v2";
/// Per-provider input-character caps.
pub const PROVIDER_MAX_TEXT_LENGTH: &[(&str, usize)] = &[
    ("edge", 5000),
    ("openai", 4096),
    ("xai", 15000),
    ("minimax", 10000),
    ("mistral", 4000),
    ("gemini", 32000),
    ("elevenlabs", 10000),
    ("neutts", 2000),
    ("kittentts", 2000),
    ("piper", 5000),
];
/// ElevenLabs model-aware caps (`tts_tool_delivery.py`).
pub const ELEVENLABS_MODEL_MAX_TEXT_LENGTH: &[(&str, usize)] = &[
    ("eleven_v3", 5000),
    ("eleven_ttv_v3", 5000),
    ("eleven_multilingual_v2", 10000),
    ("eleven_multilingual_v1", 10000),
    ("eleven_english_sts_v2", 10000),
    ("eleven_english_sts_v1", 10000),
    ("eleven_flash_v2", 30000),
    ("eleven_flash_v2_5", 40000),
];
/// Built-in TTS provider names (`tts_command_provider.py::BUILTIN_TTS_PROVIDERS`).
pub const BUILTIN_TTS_PROVIDERS: &[&str] = &[
    "edge",
    "elevenlabs",
    "openai",
    "deepinfra",
    "minimax",
    "xai",
    "mistral",
    "gemini",
    "neutts",
    "kittentts",
    "piper",
];
/// Providers whose SDK can be installed on first use (`tts_tool.py::_SDK_ON_DEMAND`).
pub const SDK_ON_DEMAND: &[&str] = &["edge", "elevenlabs", "mistral"];
/// Credential env NAMES only (never a value), pinned from `tts_tool.py` / providers.
pub const TTS_CREDENTIAL_ENV_NAMES: &[(&str, Option<&str>)] = &[
    ("edge", None),
    ("elevenlabs", Some("ELEVENLABS_API_KEY")),
    ("openai", Some("OPENAI_API_KEY")),
    ("deepinfra", Some("DEEPINFRA_API_KEY")),
    ("minimax", Some("MINIMAX_API_KEY")),
    ("xai", Some("XAI_API_KEY")),
    ("gemini", Some("GEMINI_API_KEY")),
    ("mistral", Some("MISTRAL_API_KEY")),
    ("neutts", None),
    ("kittentts", None),
    ("piper", None),
];
/// Platforms whose voice bubbles need Ogg/Opus (`tts_tool.py::OPUS_VOICE_PLATFORMS`).
pub const OPUS_VOICE_PLATFORMS: &[&str] = &["telegram", "matrix", "feishu", "whatsapp", "signal"];
/// Built-ins emitting Opus natively (`tts_tool.py::_NATIVE_OPUS_PROVIDERS`).
pub const NATIVE_OPUS_PROVIDERS: &[&str] = &["openai", "elevenlabs", "mistral", "gemini"];
/// Built-ins needing ffmpeg for Opus (`tts_tool.py::_FFMPEG_OPUS_PROVIDERS`).
pub const FFMPEG_OPUS_PROVIDERS: &[&str] =
    &["edge", "neutts", "minimax", "xai", "kittentts", "piper"];

/// Formats accepted by `transcription_common.py::SUPPORTED_FORMATS`.
pub const SUPPORTED_STT_FORMATS: &[&str] = &[
    ".aac", ".caf", ".flac", ".m4a", ".mp3", ".mp4", ".mpeg", ".mpga", ".oga", ".ogg", ".opus",
    ".wav", ".webm",
];
/// Hard read/seed cap (`transcription_common.py::MAX_FILE_SIZE`).
pub const MAX_STT_FILE_BYTES: i64 = 25 * 1024 * 1024;
/// Per-provider request byte caps (`transcription_chunking.py::_PROVIDER_MAX_BYTES`).
pub const STT_PROVIDER_MAX_BYTES: &[(&str, i64)] = &[
    ("openai", 25 * 1024 * 1024),
    ("groq", 25 * 1024 * 1024),
    ("mistral", 500 * 1024 * 1024),
    ("xai", 500 * 1024 * 1024),
    ("elevenlabs", 5 * 1024 * 1024 * 1024 - 1),
];
/// Per-provider duration caps (`transcription_chunking.py::_PROVIDER_MAX_SECONDS`).
pub const STT_PROVIDER_MAX_SECONDS: &[(&str, f64)] = &[("mistral", 3600.0)];
/// OpenAI per-model duration caps (`transcription_chunking.py::_OPENAI_MODEL_MAX_SECONDS`).
pub const OPENAI_MODEL_MAX_SECONDS: &[(&str, f64)] = &[
    ("gpt-4o-transcribe", 450.0),
    ("gpt-4o-mini-transcribe", 450.0),
    ("whisper-1", 600.0),
];
/// Built-in STT providers (`transcription_common.py::BUILTIN_STT_PROVIDERS`).
pub const BUILTIN_STT_PROVIDERS: &[&str] = &[
    "deepinfra",
    "elevenlabs",
    "groq",
    "local",
    "local_command",
    "mistral",
    "openai",
    "xai",
];
/// Cloud auto-detect priority (`transcription_tools.py::_CLOUD_PROVIDER_SPECS` order).
pub const STT_CLOUD_PRIORITY: &[&str] = &[
    "groq",
    "openai",
    "mistral",
    "xai",
    "elevenlabs",
    "deepinfra",
];

/// Silent-audio hallucinations filtered by `voice_mode_transcript.py`.
pub const WHISPER_HALLUCINATIONS: &[&str] = &[
    "amara.org",
    "bye",
    "like and subscribe",
    "please subscribe",
    "sottotitoli creati dalla comunitÃ  amara.org",
    "sous-titres",
    "sous-titres rÃ©alisÃ©s par la communautÃ© d'amara.org",
    "subscribe to my channel",
    "thank you",
    "thank you for watching",
    "thanks for watching",
    "the end",
    "untertitel von stephanie geiges",
    "www.mooji.org",
    "you",
    "Ð¿Ñ€Ð¾Ð´Ð¾Ð»Ð¶ÐµÐ½Ð¸Ðµ ÑÐ»ÐµÐ´ÑƒÐµÑ‚",
    "ã”è¦–è´ã‚ã‚ŠãŒã¨ã†ã”ã–ã„ã¾ã—ãŸ",
];
/// Default `voice.stop_phrases` (`voice_mode_transcript.py`).
pub const DEFAULT_VOICE_STOP_PHRASES: &[&str] = &["stop"];
/// Similarity ceiling for the exact-echo subset of `is_tts_echo`.
pub const TTS_ECHO_THRESHOLD: f64 = 0.6;
/// Shortest transcript allowed to match an exact window of spoken text.
pub const MIN_FRAGMENT_FOR_ECHO: usize = 10;
/// Voice-chat modes (`voice_live.py`).
pub const CHAINED_MODE: &str = "chained";
pub const GPT_LIVE_MODE: &str = "gpt-live";

/// Wake-word defaults (`wake_word.py::_DEFAULTS`).
pub const WAKE_DEFAULT_SENSITIVITY: f64 = 0.6;
pub const WAKE_DEFAULT_CONFIRMATION_FRAMES: i64 = 3;
pub const WAKE_DEFAULT_PHRASE: &str = "hey hermes";
/// Minimum gap between two wake fires (`wake_word.py::_FIRE_COOLDOWN_SECONDS`).
pub const WAKE_FIRE_COOLDOWN_SECONDS: f64 = 2.0;
/// Dead-mic peak / alert interval (`wake_word.py`).
pub const WAKE_SILENCE_PEAK: i32 = 10;
pub const WAKE_SILENCE_ALERT_SECONDS: f64 = 10.0;
/// Auto-provider preference (`wake_word.py::_PROVIDER_PREFERENCE`).
pub const WAKE_PROVIDER_PREFERENCE: &[&str] = &["openwakeword", "sherpa", "porcupine"];

// Static, non-secret reason strings. A missing-credential reason names the ENV VAR
// only; it never includes a resolved key, token, transcript or synthesized audio.
pub const REASON_EMPTY_TEXT: &str = "Text is required";
pub const REASON_INVALID_VOICE_ID: &str = "invalid ElevenLabs voice_id";
pub const REASON_CREDENTIAL_SUFFIX: &str = " not set";
pub const REASON_TTS_UNAVAILABLE: &str = "No TTS provider available";
pub const REASON_STT_DISABLED: &str = "STT is disabled";
pub const REASON_NO_STT_PROVIDER: &str = "No STT provider available";
pub const REASON_UNREGISTERED_STT: &str = "STT provider not registered";
pub const REASON_SECRET_STORE: &str = "Credential store cannot be transcribed";
pub const REASON_SYMLINK: &str = "Path is a symbolic link";
pub const REASON_MISSING_FILE: &str = "Audio file not found";
pub const REASON_NOT_FILE: &str = "Path is not a file";
pub const REASON_UNSUPPORTED_FORMAT: &str = "Unsupported format";
pub const REASON_TOO_LARGE: &str = "File too large";
pub const REASON_DURATION: &str = "Audio exceeds provider duration cap";
pub const REASON_STOP_PHRASE: &str = "voice stop phrase";
pub const REASON_HALLUCINATION: &str = "transcript is a whisper hallucination";
pub const REASON_TTS_ECHO: &str = "transcript is TTS self-capture";
pub const REASON_EMPTY_REPLY: &str = "empty reply";
pub const REASON_PLATFORM: &str = "platform has no voice delivery";
pub const REASON_VOICE_MODE_OFF: &str = "voice mode is off";
pub const REASON_TTS_DEDUP: &str = "TTS already used this turn";
pub const REASON_GPT_LIVE: &str = "gpt-live owns this turn";
pub const REASON_WAKE_DISABLED: &str = "wake word disabled";
pub const REASON_WAKE_SURFACE: &str = "wake word not enabled for this surface";
pub const REASON_WAKE_UNAVAILABLE: &str = "wake word requirements not met";
pub const REASON_WAKE_SILENT: &str = "microphone delivers only silence";

fn lookup_usize(table: &[(&str, usize)], key: &str) -> Option<usize> {
    table
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| *value)
}

fn lookup_i64(table: &[(&str, i64)], key: &str) -> Option<i64> {
    table
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| *value)
}

fn lookup_f64(table: &[(&str, f64)], key: &str) -> Option<f64> {
    table
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| *value)
}

fn clamp_f64(value: f64, lo: f64, hi: f64) -> f64 {
    value.max(lo).min(hi)
}

fn clamp_i64(value: i64, lo: i64, hi: i64) -> i64 {
    value.max(lo).min(hi)
}

// ---------------------------------------------------------------------------
// Inputs â€” every external fact is injected; nothing is read from the process.
// ---------------------------------------------------------------------------

/// TTS inputs: resolved config values plus availability/credential *booleans*.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsFacts {
    pub configured_provider: String,
    pub speed: Option<f64>,
    /// Per-call ElevenLabs `voice_id`; ignored on other providers.
    pub voice_id: Option<String>,
    /// A `tts.providers.<name>: type: command` config exists for this provider.
    pub command_provider: bool,
    pub plugin_available: bool,
    /// The provider's SDK/extra/package is already installed.
    pub base_ready: bool,
    /// The provider's credential resolves (config / .env / pool) â€” a boolean only.
    pub credential_present: bool,
    pub platform_supported: bool,
    /// `pm.install.lazy_installs_allowed` â€” install happens on first synthesis, never here.
    pub lazy_installs_allowed: bool,
    pub elevenlabs_model_id: String,
    pub max_text_length_override: Option<i64>,
    pub named_command_max_text_length: Option<i64>,
    pub text: String,
    pub want_opus: bool,
    pub output_is_ogg: bool,
    pub voice_compatible_opt_in: bool,
}

impl Default for TtsFacts {
    fn default() -> Self {
        Self {
            configured_provider: DEFAULT_TTS_PROVIDER.to_string(),
            speed: None,
            voice_id: None,
            command_provider: false,
            plugin_available: false,
            base_ready: true,
            credential_present: true,
            platform_supported: true,
            lazy_installs_allowed: true,
            elevenlabs_model_id: DEFAULT_ELEVENLABS_MODEL_ID.to_string(),
            max_text_length_override: None,
            named_command_max_text_length: None,
            text: "Hello world.".to_string(),
            want_opus: false,
            output_is_ogg: false,
            voice_compatible_opt_in: false,
        }
    }
}

/// Injected availability of each STT provider in the active profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SttAvailability {
    pub local: bool,
    pub groq: bool,
    pub openai: bool,
    pub mistral: bool,
    pub xai: bool,
    pub elevenlabs: bool,
    pub deepinfra: bool,
}

impl Default for SttAvailability {
    fn default() -> Self {
        Self {
            local: true,
            groq: false,
            openai: false,
            mistral: false,
            xai: false,
            elevenlabs: false,
            deepinfra: false,
        }
    }
}

/// STT inputs: source shape plus resolved provider availability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SttFacts {
    pub enabled: bool,
    pub provider_is_explicit: bool,
    pub explicit_provider: String,
    /// A raw `stt.provider: local` selection (the legacy seeded default does not count).
    pub local_selection_in_config: bool,
    pub availability: SttAvailability,
    pub custom_provider_available: bool,
    pub provider_model: String,
    pub suffix: String,
    pub size_bytes: i64,
    pub duration_seconds: Option<f64>,
    pub is_symlink: bool,
    pub file_exists: bool,
    pub is_regular_file: bool,
    /// `agent.file_safety` refused the path (auth.json, .env, OAuth token, ...).
    pub secret_store_path: bool,
    pub is_silk: bool,
}

impl Default for SttFacts {
    fn default() -> Self {
        Self {
            enabled: true,
            provider_is_explicit: false,
            explicit_provider: String::new(),
            local_selection_in_config: false,
            availability: SttAvailability::default(),
            custom_provider_available: false,
            provider_model: "whisper-1".to_string(),
            suffix: ".wav".to_string(),
            size_bytes: 1024,
            duration_seconds: None,
            is_symlink: false,
            file_exists: true,
            is_regular_file: true,
            secret_store_path: false,
            is_silk: false,
        }
    }
}

/// Voice-vs-text turn routing inputs. No model-route facts live here â€” those belong
/// to `hermes_backend::voice_route`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnFacts {
    /// Raw `voice.voice_chat_mode` (`chained` / `gpt-live`, underscore spelling accepted).
    pub voice_chat_mode: String,
    /// Explicit `/voice` scope: `""`, `all`, `voice_only`, `off`.
    pub explicit_voice_mode: String,
    pub auto_tts_default: bool,
    /// Raw `voice.auto_tts_mode`; an invalid value falls back to `all`.
    pub auto_tts_mode: String,
    pub is_voice_input: bool,
    pub response_nonempty: bool,
    pub tts_tool_called_this_turn: bool,
    pub streaming_tts_completed: bool,
    pub has_media_files: bool,
    pub platform: String,
    pub transcript: String,
    pub stop_phrases: Vec<String>,
    pub spoken_text: String,
    pub tts_echo_threshold: f64,
}

impl Default for TurnFacts {
    fn default() -> Self {
        Self {
            voice_chat_mode: CHAINED_MODE.to_string(),
            explicit_voice_mode: String::new(),
            auto_tts_default: false,
            auto_tts_mode: "all".to_string(),
            is_voice_input: false,
            response_nonempty: true,
            tts_tool_called_this_turn: false,
            streaming_tts_completed: false,
            has_media_files: false,
            platform: "telegram".to_string(),
            transcript: "hello there".to_string(),
            stop_phrases: vec![DEFAULT_VOICE_STOP_PHRASES[0].to_string()],
            spoken_text: String::new(),
            tts_echo_threshold: TTS_ECHO_THRESHOLD,
        }
    }
}

/// Injected engine-feature support (`pm.extras.extra_supported`) per wake provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeSupported {
    pub openwakeword: bool,
    pub sherpa: bool,
    pub porcupine: bool,
}

impl Default for WakeSupported {
    fn default() -> Self {
        Self {
            openwakeword: true,
            sherpa: false,
            porcupine: false,
        }
    }
}

/// Wake-word inputs: resolved config, injected readiness and per-frame scores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeFacts {
    pub enabled: bool,
    pub surface: String,
    pub this_surface: String,
    pub capture: String,
    pub prefer_client: bool,
    pub force_local: bool,
    pub local_input_ready: bool,
    pub provider: String,
    pub supported: WakeSupported,
    pub porcupine_key_present: bool,
    pub deps_available: bool,
    pub lazy_installs_allowed: bool,
    pub audio_available: bool,
    pub stt_ready: bool,
    pub tts_ready: bool,
    /// Raw config value; the core clamps it to 0.0..=1.0.
    pub sensitivity: f64,
    /// Raw config value; the core clamps it to 1..=10.
    pub confirmation_frames: i64,
    pub phrase: String,
    /// Max 0..1 engine score per frame (any score over the threshold marks the frame).
    pub frame_scores: Vec<Vec<f64>>,
    pub seconds_since_last_fire: f64,
    pub peak: i32,
    pub silent_seconds: f64,
}

impl Default for WakeFacts {
    fn default() -> Self {
        Self {
            enabled: true,
            surface: "auto".to_string(),
            this_surface: "cli".to_string(),
            capture: "auto".to_string(),
            prefer_client: false,
            force_local: false,
            local_input_ready: true,
            provider: "auto".to_string(),
            supported: WakeSupported::default(),
            porcupine_key_present: false,
            deps_available: true,
            lazy_installs_allowed: true,
            audio_available: true,
            stt_ready: true,
            tts_ready: true,
            sensitivity: WAKE_DEFAULT_SENSITIVITY,
            confirmation_frames: WAKE_DEFAULT_CONFIRMATION_FRAMES,
            phrase: WAKE_DEFAULT_PHRASE.to_string(),
            frame_scores: Vec::new(),
            seconds_since_last_fire: 100.0,
            peak: 3000,
            silent_seconds: 0.0,
        }
    }
}

/// All injected inputs to a gateway-voice decision.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayVoiceFacts {
    pub tts: TtsFacts,
    pub stt: SttFacts,
    pub turn: TurnFacts,
    pub wake: WakeFacts,
}

// ---------------------------------------------------------------------------
// Verdicts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TtsVerdict {
    Ready,
    RefusedEmptyText,
    RefusedInvalidVoiceId,
    RefusedMissingCredential,
    RefusedProviderUnavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TtsDecision {
    pub provider: String,
    pub speed: Option<f64>,
    pub voice_selection_active: bool,
    pub voice_override_applied: bool,
    pub max_text_length: usize,
    pub chunks: Vec<String>,
    pub chunk_count: usize,
    pub voice_compatible: bool,
    pub verdict: TtsVerdict,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SttVerdict {
    Accepted,
    RefusedDisabled,
    RefusedSecretStore,
    RefusedSymlink,
    RefusedMissingFile,
    RefusedNotRegularFile,
    RefusedUnsupportedFormat,
    RefusedOversized,
    RefusedDuration,
    RefusedNoProvider,
    RefusedUnregisteredProvider,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SttDecision {
    pub provider: String,
    pub max_bytes: i64,
    pub max_seconds: Option<f64>,
    pub exceeds_upload_limit: bool,
    pub verdict: SttVerdict,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceChatMode {
    Chained,
    GptLive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnVerdict {
    Speak,
    TextOnly,
    EndVoice,
    Ignore,
    GptLiveDelegated,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnDecision {
    pub mode: VoiceChatMode,
    pub verdict: TurnVerdict,
    pub stop_phrase: bool,
    pub hallucination: bool,
    pub tts_echo: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    Local,
    Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeVerdict {
    Disabled,
    SurfaceNotEligible,
    NotAvailable,
    SilentMic,
    Listening,
    Fired,
    CooldownIgnored,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WakeDecision {
    pub provider: String,
    pub capture: CaptureMode,
    pub surface_eligible: bool,
    pub sensitivity: f64,
    pub confirmation_frames: usize,
    pub available: bool,
    pub detected: bool,
    pub silent_mic: bool,
    pub verdict: WakeVerdict,
    pub reason: String,
}

/// The composed, byte-replayable verdict. Field order is part of the wire shape.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GatewayVoiceVerdict {
    pub tts: TtsDecision,
    pub stt: SttDecision,
    pub turn: TurnDecision,
    pub wake: WakeDecision,
}

// ---------------------------------------------------------------------------
// TTS helpers
// ---------------------------------------------------------------------------

/// `tts_tool.py::_get_provider` (plus whitespace normalization): configured provider or
/// the free `edge` default; `nous` is serviced by the OpenAI path.
pub fn tts_provider(configured: &str) -> String {
    let base = if configured.is_empty() {
        DEFAULT_TTS_PROVIDER
    } else {
        configured
    };
    let provider = base.trim().to_lowercase();
    if provider.is_empty() {
        return DEFAULT_TTS_PROVIDER.to_string();
    }
    if provider == "nous" {
        return "openai".to_string();
    }
    provider
}

fn valid_elevenlabs_voice_id(value: &str) -> bool {
    let len = value.chars().count();
    (8..=64).contains(&len)
        && value
            .chars()
            .all(|c| c.is_ascii() && c.is_ascii_alphanumeric())
}

/// `tts_tool_delivery.py::_resolve_max_text_length`.
pub fn tts_max_text_length(facts: &TtsFacts) -> usize {
    let provider = tts_provider(&facts.configured_provider);
    if let Some(override_len) = facts.max_text_length_override {
        if override_len > 0 {
            return override_len as usize;
        }
    }
    if provider == "elevenlabs" {
        let model = if facts.elevenlabs_model_id.is_empty() {
            DEFAULT_ELEVENLABS_MODEL_ID
        } else {
            facts.elevenlabs_model_id.trim()
        };
        if let Some(mapped) = lookup_usize(ELEVENLABS_MODEL_MAX_TEXT_LENGTH, model) {
            return mapped;
        }
    }
    if let Some(cap) = lookup_usize(PROVIDER_MAX_TEXT_LENGTH, &provider) {
        return cap;
    }
    if !BUILTIN_TTS_PROVIDERS.contains(&provider.as_str()) && facts.command_provider {
        return facts
            .named_command_max_text_length
            .filter(|value| *value > 0)
            .map(|value| value as usize)
            .unwrap_or(DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH);
    }
    FALLBACK_MAX_TEXT_LENGTH
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// Greedy join with single spaces; an over-long piece flushes and hard-slices.
fn pack_under_cap(pieces: &[String], max_chars: usize, slice_oversized: bool) -> Vec<String> {
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for piece in pieces {
        if slice_oversized && char_len(piece) > max_chars {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            let chars: Vec<char> = piece.chars().collect();
            for start in (0..chars.len()).step_by(max_chars) {
                let end = (start + max_chars).min(chars.len());
                chunks.push(chars[start..end].iter().copied().collect());
            }
            continue;
        }
        let candidate = if current.is_empty() {
            piece.clone()
        } else {
            format!("{current} {piece}")
        };
        if !current.is_empty() && char_len(&candidate) > max_chars {
            chunks.push(std::mem::take(&mut current));
            current = piece.clone();
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Split on whitespace that follows `. ! ? ; : ,` (`re.split` lookbehind).
fn split_sentences(normalized: &str) -> Vec<String> {
    let chars: Vec<char> = normalized.chars().collect();
    let is_punctuation = |c: char| matches!(c, '.' | '!' | '?' | ';' | ':' | ',');
    let mut out: Vec<String> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_whitespace() && i > start && is_punctuation(chars[i - 1]) {
            out.push(chars[start..i].iter().copied().collect());
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    if start < chars.len() {
        out.push(chars[start..].iter().copied().collect());
    }
    out
}

/// `tts_tool_delivery.py::_split_text_for_tts` â€” never silently truncates.
pub fn split_text_for_tts(text: &str, max_chars: usize) -> Vec<String> {
    let cap = if max_chars == 0 {
        FALLBACK_MAX_TEXT_LENGTH
    } else {
        max_chars
    };
    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return Vec::new();
    }
    if char_len(&normalized) <= cap {
        return vec![normalized];
    }
    let mut expanded: Vec<String> = Vec::new();
    for sentence in split_sentences(&normalized) {
        if char_len(&sentence) <= cap {
            expanded.push(sentence);
        } else {
            let words: Vec<String> = sentence.split_whitespace().map(str::to_string).collect();
            expanded.extend(pack_under_cap(&words, cap, true));
        }
    }
    pack_under_cap(&expanded, cap, false)
}

/// `tts_tool.py::_finalize_voice_delivery` eligibility (conversion result is host-owned).
fn tts_voice_compatible(facts: &TtsFacts, provider: &str) -> bool {
    if facts.command_provider || !BUILTIN_TTS_PROVIDERS.contains(&provider) {
        return facts.voice_compatible_opt_in;
    }
    if facts.want_opus && FFMPEG_OPUS_PROVIDERS.contains(&provider) && !facts.output_is_ogg {
        return true;
    }
    NATIVE_OPUS_PROVIDERS.contains(&provider) && facts.want_opus && facts.output_is_ogg
}

/// `tts_tool.py::text_to_speech_tool` + `_apply_*` + `check_tts_requirements` decisions.
pub fn tts_decision(facts: &TtsFacts) -> TtsDecision {
    let provider = tts_provider(&facts.configured_provider);
    let speed = facts.speed.map(|value| clamp_f64(value, 0.25, 4.0));
    let max_text_length = tts_max_text_length(facts);
    let voice_selection_active = provider == "elevenlabs" && !facts.command_provider;
    let voice_id = facts.voice_id.as_deref().unwrap_or("").trim();
    let mut voice_override_applied = false;
    let mut verdict = TtsVerdict::Ready;
    let mut reason = String::new();

    if facts.text.trim().is_empty() {
        verdict = TtsVerdict::RefusedEmptyText;
        reason = REASON_EMPTY_TEXT.to_string();
    } else if !voice_id.is_empty() && voice_selection_active && !valid_elevenlabs_voice_id(voice_id)
    {
        verdict = TtsVerdict::RefusedInvalidVoiceId;
        reason = REASON_INVALID_VOICE_ID.to_string();
    } else {
        voice_override_applied = !voice_id.is_empty() && voice_selection_active;
        let credential_name = TTS_CREDENTIAL_ENV_NAMES
            .iter()
            .find(|entry| entry.0 == provider.as_str())
            .and_then(|entry| entry.1);
        if credential_name.is_some() && !facts.credential_present {
            verdict = TtsVerdict::RefusedMissingCredential;
            reason = format!(
                "{}{}",
                credential_name.unwrap_or(""),
                REASON_CREDENTIAL_SUFFIX
            );
        } else if !facts.command_provider
            && BUILTIN_TTS_PROVIDERS.contains(&provider.as_str())
            && !facts.base_ready
        {
            // `_ready_after_first_use_install`: an install cannot conjure a key, and only
            // on-demand SDKs can install on a supported platform.
            let can_install = SDK_ON_DEMAND.contains(&provider.as_str())
                && facts.platform_supported
                && facts.lazy_installs_allowed
                && (credential_name.is_none() || facts.credential_present);
            if !can_install {
                verdict = TtsVerdict::RefusedProviderUnavailable;
                reason = REASON_TTS_UNAVAILABLE.to_string();
            }
        } else if !facts.command_provider
            && !BUILTIN_TTS_PROVIDERS.contains(&provider.as_str())
            && !facts.plugin_available
        {
            verdict = TtsVerdict::RefusedProviderUnavailable;
            reason = REASON_TTS_UNAVAILABLE.to_string();
        }
    }

    let ready = verdict == TtsVerdict::Ready;
    let chunks = if ready {
        split_text_for_tts(&facts.text, max_text_length)
    } else {
        Vec::new()
    };
    let chunk_count = chunks.len();
    let voice_compatible = ready && tts_voice_compatible(facts, &provider);
    TtsDecision {
        provider,
        speed,
        voice_selection_active,
        voice_override_applied,
        max_text_length,
        chunks,
        chunk_count,
        voice_compatible,
        verdict,
        reason,
    }
}

// ---------------------------------------------------------------------------
// STT helpers
// ---------------------------------------------------------------------------

fn stt_provider(facts: &SttFacts) -> String {
    if !facts.enabled {
        return "none".to_string();
    }
    let availability = &facts.availability;
    if facts.provider_is_explicit {
        let mut provider = facts.explicit_provider.trim().to_lowercase();
        if provider == "nous" {
            provider = "openai".to_string();
        }
        if provider == "local" && !facts.local_selection_in_config {
            // Legacy seeded `stt.provider: local` is not an explicit pick.
        } else if provider == "local" || provider == "local_command" {
            let ok = if provider == "local" {
                availability.local
            } else {
                false
            };
            return if ok { provider } else { "none".to_string() };
        } else if !provider.is_empty() {
            if BUILTIN_STT_PROVIDERS.contains(&provider.as_str()) {
                let ok = match provider.as_str() {
                    "groq" => availability.groq,
                    "openai" => availability.openai,
                    "mistral" => availability.mistral,
                    "xai" => availability.xai,
                    "elevenlabs" => availability.elevenlabs,
                    "deepinfra" => availability.deepinfra,
                    "local" => availability.local,
                    _ => false,
                };
                return if ok { provider } else { "none".to_string() };
            }
            // Unknown explicit names pass through untouched to the dispatcher.
            return provider;
        }
    }
    if availability.local {
        return "local".to_string();
    }
    for name in STT_CLOUD_PRIORITY {
        let ok = match *name {
            "groq" => availability.groq,
            "openai" => availability.openai,
            "mistral" => availability.mistral,
            "xai" => availability.xai,
            "elevenlabs" => availability.elevenlabs,
            "deepinfra" => availability.deepinfra,
            _ => false,
        };
        if ok {
            return (*name).to_string();
        }
    }
    "none".to_string()
}

/// `transcription_chunking.py::upload_limit`.
pub fn upload_limit(provider: &str, model: &str) -> (i64, Option<f64>) {
    let mut max_seconds = lookup_f64(STT_PROVIDER_MAX_SECONDS, provider);
    if provider == "openai" {
        max_seconds = lookup_f64(OPENAI_MODEL_MAX_SECONDS, model);
    }
    (
        lookup_i64(STT_PROVIDER_MAX_BYTES, provider).unwrap_or(MAX_STT_FILE_BYTES),
        max_seconds,
    )
}

/// `transcription_tools.py::_transcribe_prepared_audio` gates, fail-closed.
pub fn stt_decision(facts: &SttFacts) -> SttDecision {
    let provider = stt_provider(facts);
    let (max_bytes, max_seconds) = upload_limit(&provider, &facts.provider_model);
    let mut verdict = SttVerdict::Accepted;
    let mut reason = String::new();
    let mut exceeds = false;

    if !facts.enabled {
        verdict = SttVerdict::RefusedDisabled;
        reason = REASON_STT_DISABLED.to_string();
    } else if facts.secret_store_path {
        verdict = SttVerdict::RefusedSecretStore;
        reason = REASON_SECRET_STORE.to_string();
    } else if facts.is_symlink {
        verdict = SttVerdict::RefusedSymlink;
        reason = REASON_SYMLINK.to_string();
    } else if !facts.file_exists {
        verdict = SttVerdict::RefusedMissingFile;
        reason = REASON_MISSING_FILE.to_string();
    } else if !facts.is_regular_file {
        verdict = SttVerdict::RefusedNotRegularFile;
        reason = REASON_NOT_FILE.to_string();
    } else if !SUPPORTED_STT_FORMATS.contains(&facts.suffix.to_lowercase().as_str()) {
        verdict = SttVerdict::RefusedUnsupportedFormat;
        reason = REASON_UNSUPPORTED_FORMAT.to_string();
    } else if facts.is_silk && facts.size_bytes > MAX_STT_FILE_BYTES {
        verdict = SttVerdict::RefusedOversized;
        reason = REASON_TOO_LARGE.to_string();
        exceeds = true;
    } else if provider == "none" {
        verdict = SttVerdict::RefusedNoProvider;
        reason = REASON_NO_STT_PROVIDER.to_string();
    } else if !BUILTIN_STT_PROVIDERS.contains(&provider.as_str())
        && !facts.custom_provider_available
    {
        verdict = SttVerdict::RefusedUnregisteredProvider;
        reason = REASON_UNREGISTERED_STT.to_string();
    } else {
        let remote = provider != "local" && provider != "local_command";
        let over_bytes = facts.size_bytes > max_bytes;
        let over_duration = match (max_seconds, facts.duration_seconds) {
            (Some(limit), Some(duration)) => duration > limit,
            _ => false,
        };
        exceeds = remote && (over_bytes || over_duration);
        if exceeds {
            if over_bytes {
                verdict = SttVerdict::RefusedOversized;
                reason = REASON_TOO_LARGE.to_string();
            } else {
                verdict = SttVerdict::RefusedDuration;
                reason = REASON_DURATION.to_string();
            }
        }
    }

    SttDecision {
        provider,
        max_bytes,
        max_seconds,
        exceeds_upload_limit: exceeds,
        verdict,
        reason,
    }
}

// ---------------------------------------------------------------------------
// Voice-mode turn routing helpers
// ---------------------------------------------------------------------------

fn voice_chat_mode(raw: &str) -> VoiceChatMode {
    let base = if raw.is_empty() { CHAINED_MODE } else { raw };
    let mode = base.trim().to_lowercase().replace('_', "-");
    if mode == GPT_LIVE_MODE || mode == "gptlive" || mode == "live" {
        VoiceChatMode::GptLive
    } else {
        VoiceChatMode::Chained
    }
}

fn is_stop_phrase(transcript: &str, stop_phrases: &[String]) -> bool {
    let cleaned = transcript
        .trim()
        .to_lowercase()
        .trim_matches(|c: char| {
            matches!(
                c,
                '.' | ',' | '!' | '?' | ';' | ':' | ' ' | '\t' | '\n' | '\r' | '"' | '\''
            )
        })
        .to_string();
    !cleaned.is_empty() && stop_phrases.iter().any(|phrase| phrase == &cleaned)
}

fn is_hallucination(transcript: &str) -> bool {
    let cleaned = transcript.trim().to_lowercase();
    if cleaned.is_empty() {
        return true;
    }
    if WHISPER_HALLUCINATIONS.contains(&cleaned.trim_end_matches(['.', '!'])) {
        return true;
    }
    if cleaned
        .chars()
        .all(|c| c.is_whitespace() || c == '.' || c == ',' || c == '!')
    {
        return true;
    }
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    fn strip_word(word: &str) -> &str {
        word.trim_matches(['.', ',', '!'])
    }
    let mut i = 0usize;
    while i < words.len() {
        let word = strip_word(words[i]);
        if i + 1 < words.len()
            && ((word == "thank" && strip_word(words[i + 1]) == "you")
                || (word == "the" && strip_word(words[i + 1]) == "end"))
        {
            i += 2;
        } else if matches!(word, "thanks" | "bye" | "you" | "ok" | "okay") {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

fn normalize_for_echo(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Exact-equality / exact-window subset of `voice_mode_transcript.py::is_tts_echo`
/// (the general difflib similarity stays host-owned; see the module PARTIAL note).
fn is_tts_echo(transcript: &str, spoken: &str, threshold: f64) -> bool {
    let a = normalize_for_echo(transcript);
    let b = normalize_for_echo(spoken);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let matched = a == b
        || (char_len(&a) >= MIN_FRAGMENT_FOR_ECHO && char_len(&a) < char_len(&b) && b.contains(&a));
    matched && threshold <= 1.0
}

/// Voice-vs-text reply routing (no model route binding â€” that is `voice_route.rs`).
pub fn turn_decision(facts: &TurnFacts) -> TurnDecision {
    let mode = voice_chat_mode(&facts.voice_chat_mode);
    let auto_owned = if facts.auto_tts_mode.is_empty() {
        "all".to_string()
    } else {
        facts.auto_tts_mode.trim().to_lowercase()
    };
    let auto_mode: &str = if auto_owned == "all" || auto_owned == "voice_only" {
        auto_owned.as_str()
    } else {
        "all"
    };
    let stop = is_stop_phrase(&facts.transcript, &facts.stop_phrases);
    let hallucination = is_hallucination(&facts.transcript);
    let echo = is_tts_echo(
        &facts.transcript,
        &facts.spoken_text,
        facts.tts_echo_threshold,
    );
    let mut verdict = TurnVerdict::TextOnly;
    let mut reason = String::new();

    if mode == VoiceChatMode::GptLive {
        verdict = TurnVerdict::GptLiveDelegated;
        reason = REASON_GPT_LIVE.to_string();
    } else if stop {
        verdict = TurnVerdict::EndVoice;
        reason = REASON_STOP_PHRASE.to_string();
    } else if hallucination {
        verdict = TurnVerdict::Ignore;
        reason = REASON_HALLUCINATION.to_string();
    } else if echo {
        verdict = TurnVerdict::Ignore;
        reason = REASON_TTS_ECHO.to_string();
    } else if !facts.response_nonempty {
        reason = REASON_EMPTY_REPLY.to_string();
    } else if facts.platform == "a2a" || facts.platform == "local" {
        reason = REASON_PLATFORM.to_string();
    } else if facts.explicit_voice_mode == "off" {
        reason = REASON_VOICE_MODE_OFF.to_string();
    } else {
        let speak = match facts.explicit_voice_mode.as_str() {
            "all" => true,
            "voice_only" => facts.is_voice_input,
            _ => facts.auto_tts_default && (auto_mode == "all" || facts.is_voice_input),
        };
        let mut speak = speak;
        if speak && facts.is_voice_input && facts.has_media_files {
            speak = false;
        }
        if speak && (facts.tts_tool_called_this_turn || facts.streaming_tts_completed) {
            speak = false;
            reason = REASON_TTS_DEDUP.to_string();
        }
        if speak {
            verdict = TurnVerdict::Speak;
        }
    }

    TurnDecision {
        mode,
        verdict,
        stop_phrase: stop,
        hallucination,
        tts_echo: echo,
        reason,
    }
}

// ---------------------------------------------------------------------------
// Wake-word helpers
// ---------------------------------------------------------------------------

fn wake_provider(facts: &WakeFacts) -> String {
    let raw_owned = if facts.provider.is_empty() {
        "auto".to_string()
    } else {
        facts.provider.trim().to_lowercase()
    };
    let raw = raw_owned.as_str();
    if raw != "auto" {
        return raw.to_string();
    }
    for name in WAKE_PROVIDER_PREFERENCE {
        let supported = match *name {
            "openwakeword" => facts.supported.openwakeword,
            "sherpa" => facts.supported.sherpa,
            "porcupine" => facts.supported.porcupine,
            _ => false,
        };
        if supported {
            return (*name).to_string();
        }
    }
    "porcupine".to_string()
}

fn wake_capture(facts: &WakeFacts) -> CaptureMode {
    if facts.force_local {
        return CaptureMode::Local;
    }
    let capture_owned = if facts.capture.is_empty() {
        "auto".to_string()
    } else {
        facts.capture.trim().to_lowercase()
    };
    let raw = capture_owned.as_str();
    if raw == "client" || raw == "remote" || raw == "external" {
        return CaptureMode::Client;
    }
    if raw != "local" && facts.prefer_client && !facts.local_input_ready {
        return CaptureMode::Client;
    }
    CaptureMode::Local
}

/// Wake-word activation verdict with sensitivity/confirmation/cooldown gating.
pub fn wake_decision(facts: &WakeFacts) -> WakeDecision {
    let provider = wake_provider(facts);
    let capture = wake_capture(facts);
    let surface_owned = if facts.surface.is_empty() {
        "auto".to_string()
    } else {
        facts.surface.trim().to_lowercase()
    };
    let this_surface = facts.this_surface.trim().to_lowercase();
    let want = surface_owned.as_str();
    let surface_eligible = facts.enabled && (want == "auto" || want == this_surface.as_str());
    let sensitivity = clamp_f64(facts.sensitivity, 0.0, 1.0);
    let confirmations = clamp_i64(facts.confirmation_frames, 1, 10) as usize;

    let deps = facts.deps_available;
    let lazy = facts.lazy_installs_allowed;
    let provider_supported = match provider.as_str() {
        "openwakeword" => facts.supported.openwakeword,
        "sherpa" => facts.supported.sherpa,
        "porcupine" => facts.supported.porcupine,
        _ => false,
    };
    let platform_ok = deps || provider_supported;
    let key_ok = provider != "porcupine" || facts.porcupine_key_present;
    let mic_ok = if capture == CaptureMode::Client {
        deps || lazy
    } else {
        (deps && facts.audio_available) || (!deps && lazy)
    };
    let available = platform_ok && key_ok && facts.stt_ready && facts.tts_ready && mic_ok;

    let mut streak = 0usize;
    let mut candidate = false;
    for frame in &facts.frame_scores {
        if frame.iter().any(|score| *score >= sensitivity) {
            streak += 1;
            if streak >= confirmations {
                candidate = true;
                streak = 0;
            }
        } else {
            streak = 0;
        }
    }
    let detected = candidate && facts.seconds_since_last_fire >= WAKE_FIRE_COOLDOWN_SECONDS;
    let silent_mic =
        facts.peak <= WAKE_SILENCE_PEAK && facts.silent_seconds >= WAKE_SILENCE_ALERT_SECONDS;

    let mut verdict = WakeVerdict::Listening;
    let mut reason = String::new();
    if !facts.enabled {
        verdict = WakeVerdict::Disabled;
        reason = REASON_WAKE_DISABLED.to_string();
    } else if !surface_eligible {
        verdict = WakeVerdict::SurfaceNotEligible;
        reason = REASON_WAKE_SURFACE.to_string();
    } else if !available {
        verdict = WakeVerdict::NotAvailable;
        reason = REASON_WAKE_UNAVAILABLE.to_string();
    } else if silent_mic {
        verdict = WakeVerdict::SilentMic;
        reason = REASON_WAKE_SILENT.to_string();
    } else if detected {
        verdict = WakeVerdict::Fired;
    } else if candidate {
        verdict = WakeVerdict::CooldownIgnored;
    }

    WakeDecision {
        provider,
        capture,
        surface_eligible,
        sensitivity,
        confirmation_frames: confirmations,
        available,
        detected,
        silent_mic,
        verdict,
        reason,
    }
}

/// Compose all four decisions over one injected fact bundle.
pub fn decide(facts: &GatewayVoiceFacts) -> GatewayVoiceVerdict {
    GatewayVoiceVerdict {
        tts: tts_decision(&facts.tts),
        stt: stt_decision(&facts.stt),
        turn: turn_decision(&facts.turn),
        wake: wake_decision(&facts.wake),
    }
}
