mod action;
mod catalog;
mod chat;
mod context;
mod desktop_sessions;
mod inbox;
mod invocation;
mod parse;
mod profile;
mod runner;
mod sessions;
mod settings;
mod template;
mod writer;

pub use action::{ANSWER_WORKING_DIR, AgentAction, BUILD_WORKING_DIR, answers_without_tool_limit};
pub use catalog::{CliHit, already_installed, resolve_program, scan_clis};
pub use chat::{ChatMessage, ChatReply, ToolCall, ToolSpec, list_models, next_turn};
pub use context::{
    MessageContext, ThreadMessage, build_follow_up_prompt, build_prompt, build_session_prompt,
    build_wakeup_prompt, untrusted,
};
pub use desktop_sessions::{DesktopSession, desktop_sessions};
pub use inbox::{DeliveryError, deliver, inbox_frame};
pub use invocation::{
    Invocation, InvocationError, McpEndpoint, RunPlan, build_invocation, can_be_woken,
    kill_process_invocation, linux_path, open_session_invocation, resume_invocation,
    supports_resume, uses_mcp, version_check_invocation, wsl_path, wsl_stop_invocation,
    wsl_unc_distro,
};
pub use parse::{OutputParser, RunEvent, parse_line};
pub use profile::{AgentBackend, AgentProfile, Environment, OutputFormat};
pub use runner::{
    RunOutcome, RunStatus, RunUpdate, probe, run, run_stop_invocation, run_stop_invocation_within,
    user_command,
};
pub use sessions::{
    ExternalSession, RunningSession, encode_project_dir, live_session_names, resolve_project_dir,
    running_sessions, scan_external_sessions,
};
pub use settings::{
    AgentSettings, DEFAULT_PROOFREAD_PROMPT, RECENT_WORKING_DIR_LIMIT, SETTINGS_KEY,
    SettingsProblem,
};
pub use template::{UnknownPlaceholder, Values, placeholders_in, render, split_command};
pub use writer::{complete_text, writes_without_tool_limit};

pub fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
