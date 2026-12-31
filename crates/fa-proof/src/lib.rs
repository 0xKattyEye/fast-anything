//! fast-anything: comparing an edited copy of the code with the original.
//!
//! This crate holds what behaviour is compared with. Every comparison in it is read against a control (the
//! original against itself), because a comparison without a control proves nothing:
//!
//! - [`compare`]: are two answers of a function the same, under the `[compare]` rules?
//! - [`fuzz`]: new inputs made from recorded ones, on wire values.
//! - [`output`]: does a run print and write what the original does?
//! - [`dbstate`]: a SQLite database read and compared by content.
//! - [`scope`]: what a change may touch, and whether it looks for the check.
//! - [`writes`]: did the run change the outside world the same way?
//! - [`session`]: one running harness.
//!
//! Nothing here drives trees, git or timing runs: that is the job of the worker, built on top of
//! these blocks.

mod b64;
pub mod compare;
pub mod dbstate;
pub mod fuzz;
pub mod output;
pub mod scope;
pub mod session;
pub mod writes;
