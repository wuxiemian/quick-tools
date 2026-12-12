//! Core model, configuration and launching for QuickTools.
//!
//! This crate deliberately has no COM dependencies so that the shell extension
//! and the test launcher share exactly the same command behaviour.

pub mod config;
mod dialog;
pub mod host;
pub mod launch;
pub mod log;
pub mod platform;
pub mod script;
pub mod template;
pub mod unlock;

pub use config::{
    config_dir, config_path, ensure_config_file, load_config, load_config_cached, Action,
    CommandRequirements, CommandSpec, ErrorUi, Invocation, LoadedConfig, Scope, ScriptMode,
    ScriptSpec, ShellRequest,
};
pub use host::{HeadlessHost, Host};
pub use launch::{execute, ExecutionContext};
