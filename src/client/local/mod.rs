// INFO:
// -----------------------------------------------------------------------------
// Name: mod.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-25
// Description: Local client submodules declarations
// -----------------------------------------------------------------------------

pub mod broadcaster;
pub mod output;
pub mod sink;
pub mod status;
pub mod target;
pub mod tmux;

pub use target::TargetState;
