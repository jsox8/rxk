pub mod builds;
pub mod cli;
pub mod compile;
pub mod config;
pub mod daemon;
pub mod data;
pub mod deps;
pub mod files;
pub mod git;
pub mod home;
pub mod manifest;
pub mod mcp;
pub mod plan;
pub mod plugin;
pub mod project;
pub mod protocol;
pub mod scan;
pub mod server;
pub mod target;
pub mod trace;
pub mod watch;

pub type Result<T, E = Problem> = std::result::Result<T, E>;

pub use protocol::Problem;
