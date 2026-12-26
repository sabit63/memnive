#[path = "../../../history-guest/src/agy.rs"]
pub(crate) mod agy_projection;
pub(crate) use parser::HistoryParser;
pub(crate) use reader::agy::MAX_CONVERSATION_BYTES;
#[path = "../../../history-guest/src/claude.rs"]
mod claude_projection;
#[cfg(test)]
#[path = "../../../history-guest/src/input.rs"]
mod input;
mod parser;
mod roots;
use crate::process_environment::InvalidEnvironment;
pub(crate) use roots::default_root;
#[path = "../../../history-guest/src/projection.rs"]
mod projection;
pub(crate) use projection::Projection;
pub(crate) mod chunks;
pub(crate) mod reader;
pub(crate) mod reason;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{agy_conversation, agy_step, write_steps};
