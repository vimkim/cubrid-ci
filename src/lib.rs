pub mod build_info;
pub mod cli;
pub mod commit_collect;
pub mod config;
pub mod diff;
pub mod doctor;
pub mod error;
pub mod gha_collect;
pub mod gha_evidence;
pub mod model;
pub mod observation;
pub mod progress;
pub mod status;
pub mod storage;
pub mod tools;
pub mod verify;

pub use cli::Cli;
pub use error::{AppError, ExitKind};
