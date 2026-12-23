//! Steps of project and organization deletion (ticket 4-06, ADR-0007 p. 7).
//!
//! Each step lives in its own store's module and runs with that store's role;
//! the runner core (S14) orders them and [`cycle`] is what the worker runs
//! (S21).

pub mod ack;
pub mod ch;
pub mod copy;
pub mod cycle;
pub mod journal;
pub mod purge;
pub mod retry;
pub mod runner;
pub mod steps;
pub mod verify;
