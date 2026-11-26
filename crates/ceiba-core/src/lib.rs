//! Ceiba session core, the same for every CLI: session model, list state, prompts, private files and token totals.

pub mod accounts;
pub mod catalog;
pub mod discovery;
pub mod launch;
pub mod private;
pub mod prompts;
pub mod session;
pub mod state;
pub mod tokens;

pub use discovery::{ScanConfig, Scope, SessionRoot, SessionStore};
pub use prompts::{default_prompts_dir, list_prompts, load_prompt, load_prompt_from};
pub use session::{Agent, ModelInUse, Session, TokenUsage};
pub use state::{Category, State};
pub use tokens::Aggregate;
