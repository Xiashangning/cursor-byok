//! Real Node bridge + fake provider text-turn matrix.

#[path = "../support/model.rs"]
mod support;

#[path = "../support/deno.rs"]
mod deno_support;

mod reset_offline;
mod routing_switch;
mod storage_turn;
mod text_turn;
mod tools_turn;
mod worktree_child;
