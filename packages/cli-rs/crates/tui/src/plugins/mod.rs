pub mod approve;
pub mod btw;
pub mod diffs;
pub mod fallback;
pub mod fetch;
pub mod goal;
pub mod home_footer;
pub mod host;
pub mod manager;
pub mod notifications;
pub mod panel;
pub mod prompt_footer;
pub mod prompt_home_end;
pub mod prompt_tokens;
pub mod sidebar_context;
pub mod sidebar_footer;
pub mod sidebar_identity;
pub mod sidebar_limit;
pub mod sidebar_mcp;
pub mod sidebar_notes;
pub mod sidebar_title_rename;
pub mod sidebar_todo;
pub mod stats;

mod keep;

pub(crate) use keep::{hidden, kept, recent};
