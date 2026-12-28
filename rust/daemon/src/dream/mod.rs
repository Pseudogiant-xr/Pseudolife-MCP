//! Dream cycle contracts: the cursor engine, the extractor client and the
//! `memory_dream` actions served on `/mcp`.
#![allow(dead_code)]

pub mod candidates;
pub mod curation_judge;
pub mod cursors;
pub mod deep;
pub mod extractor;
pub mod flight;
pub mod gates;
pub mod judge;
pub mod judge_agreement;
pub mod judge_health;
pub mod lessons;
pub mod members_hint;
pub mod prompts;
pub mod py_json_error;
pub mod queue_judges;
pub mod relations;
pub mod review_judgments;
pub mod rollback;
pub mod run;
mod served;
pub mod service;
pub mod stage_calls;
pub mod stages;
pub mod stall_text;
pub mod ticks;
pub mod token;
mod undo_slot;
