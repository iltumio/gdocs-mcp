pub mod apps_script_shared;
pub mod create_apps_script_project;
pub mod get_apps_script_content;
pub mod update_apps_script_content;

use crate::mcp::ToolRegistry;

/// Registers Apps Script project tools.
///
/// These require the Apps Script API to be enabled per account at
/// https://script.google.com/home/usersettings and the script.projects OAuth scope.
pub fn register_script_tools(registry: &mut ToolRegistry) {
    create_apps_script_project::register(registry);
    get_apps_script_content::register(registry);
    update_apps_script_content::register(registry);
}
