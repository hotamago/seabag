//! Archive engine of Seabag. See `docs/ARCHITECTURE.md`.
//!
//! Applications use [`client`] and the messages in [`proto`]. The rest runs in the worker process.

pub mod client;
mod collect;
mod commit;
mod create;
mod deflate;
mod edit;
pub mod hash;
mod indexed;
mod location;
pub mod names;
mod open;
mod output;
mod parallel;
pub mod proto;
mod sandbox;
mod select;
pub mod session;
mod sevenzip;
mod sink;
mod stream;
pub mod worker;
mod zip;
