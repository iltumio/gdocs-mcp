pub mod comments;
pub mod core;
pub mod formatting;
pub mod structure;
pub mod structure_helpers;

use crate::mcp::ToolRegistry;

pub fn register_docs_tools(registry: &mut ToolRegistry) {
    core::register(registry);
    structure::register(registry);
    formatting::register(registry);
    comments::register(registry);
}
