// INFO:
// -----------------------------------------------------------------------------
// Name: mod.rs
// Version: 1.0.0 (insecure, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-25
// Description: Local client submodules declarations
// -----------------------------------------------------------------------------

pub mod broadcaster;
pub mod ipc;
pub mod output;
pub mod sink;
pub mod status;
pub mod target;
pub mod tmux;

pub use target::TargetState;
