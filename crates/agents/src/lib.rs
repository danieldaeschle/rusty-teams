mod action;
mod catalog;
mod chat;
mod context;
mod desktop_sessions;
mod inbox;
mod invocation;
mod panel_session;
mod parse;
mod process_tree;
mod profile;
mod runner;
mod saved_process;
mod sessions;
mod settings;
mod template;

pub use action::{ANSWER_WORKING_DIR, AgentAction, BUILD_WORKING_DIR, answers_without_tool_limit};
pub use catalog::{CliHit, already_installed, resolve_program, scan_clis};
pub use chat::{
    ChatMessage, ChatReply, ToolCall, ToolSpec, complete_text, is_non_loopback_http, list_models,
    next_turn,
};
pub use context::{
    CHAT_ASK_SYSTEM, ChangedMessages, ChatTurn, MessageContext, ThreadMessage, build_chat_prompt,
    build_followup_chat_prompt, build_initial_chat_prompt, build_prompt,
    build_restored_chat_prompt, build_session_prompt, build_wakeup_prompt,
};
pub use desktop_sessions::{DesktopSession, desktop_sessions};
pub use inbox::{DeliveryError, deliver, inbox_frame};
pub use invocation::{
    AcpActionConfig, Invocation, InvocationError, McpEndpoint, ProcessMark, RunPlan,
    build_invocation, can_be_woken, can_open_session_id, kill_process_started_since, linux_path,
    open_session_invocation, resume_invocation, supports_resume, version_check_invocation,
    wsl_path, wsl_run_stop_invocation, wsl_unc_distro,
};
pub use panel_session::policy::{
    AcpPermissionPolicy, READ_ONLY_TEAMS_TOOLS, friendly_tool_step as panel_session_step,
};
pub use panel_session::{
    PanelInterruptHandle, PanelModelOption, PanelProcess, PanelProtocol, PanelSession,
    PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome, ProbeOutcome, detect_panel_protocol,
    ignored_panel_profile, ignored_panel_provider, is_stateful_panel_profile, list_panel_models,
    probe_acp_agent,
};
pub use parse::{OutputParser, RunEvent, parse_line};
pub use profile::{AgentBackend, AgentProfile, Environment, OutputFormat, normalize_endpoint_url};
pub use runner::{
    RunOutcome, RunStatus, RunUpdate, probe, run, run_stop_invocation, run_stop_invocation_within,
    user_command,
};
pub use saved_process::{LeftRunning, ProcessStop};
pub use sessions::{
    ExternalSession, RunningSession, encode_project_dir, live_session_names, resolve_project_dir,
    running_sessions, scan_external_sessions,
};
pub use settings::{
    AcpAgent, AgentSettings, RECENT_WORKING_DIR_LIMIT, SETTINGS_KEY, SavedDestination,
    SettingsProblem,
};
pub use template::{UnknownPlaceholder, Values, placeholders_in, render, split_command};

pub fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
