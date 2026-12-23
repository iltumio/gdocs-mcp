pub mod attachment_guard;
pub mod download_attachment;
pub mod drafts;
pub mod helpers;
pub mod messages;
pub mod triage;

use crate::mcp::ToolRegistry;

pub fn register_gmail_tools(registry: &mut ToolRegistry) {
    messages::register_message_tools(registry);
    download_attachment::register_download_message_attachment(registry);
    messages::register_message_action_tools(registry);
    drafts::register_draft_tools(registry);
    triage::register_triage_inbox(registry);
}
