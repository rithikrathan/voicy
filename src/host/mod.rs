// INFO:
// -----------------------------------------------------------------------------
// Name: mod.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Host integration modules: MCP, output, sink, status, target, and tmux.
// -----------------------------------------------------------------------------

pub mod mcp;
pub mod output;
pub mod sink;
pub mod status;
pub mod target;
pub mod tmux;

pub use target::TargetState;
