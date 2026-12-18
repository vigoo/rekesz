// A custom test harness does not apply libtest's implicit dead-code and
// unused-import allowances to the library under test.
#![cfg_attr(test, allow(dead_code, unused_imports))]

pub mod accessibility;
pub mod album_move;
pub mod catalog;
pub mod config;
pub mod controller;
pub mod discovery;
pub mod export;
pub mod face_engine;
pub mod formats;
pub mod import;
pub mod map;
pub mod metadata;
pub mod preview;
pub mod rendering;
pub mod scheduler;
pub mod sources;
pub mod stories;
pub mod trace;
pub mod ui;

#[cfg(test)]
test_r::enable!();
