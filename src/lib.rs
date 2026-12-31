pub mod cli;
pub mod compile;
pub mod config;
pub mod daemon;
pub mod git;
pub mod home;
pub mod manifest;
pub mod plan;
pub mod plugin;
pub mod protocol;
pub mod scan;
pub mod server;
pub mod target;
pub mod watch;

pub type Result<T, E = Problem> = std::result::Result<T, E>;

pub use protocol::Problem;
