pub mod create_event;
pub mod delete_event;
pub mod helpers;
pub mod list_events;
pub mod quick_add_event;
pub mod update_event;

use crate::mcp::ToolRegistry;

pub fn register_calendar_tools(registry: &mut ToolRegistry) {
    list_events::register(registry);
    create_event::register(registry);
    update_event::register(registry);
    delete_event::register(registry);
    quick_add_event::register(registry);
}
