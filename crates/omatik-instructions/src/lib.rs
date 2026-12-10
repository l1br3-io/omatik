//! Decides what the model is told in front of the prompt: `AGENTS.md`
//! files and skills, dropped into a project as plain files. Fills the
//! core's `Instructions` slot (`omatik_core::adapter::Instructions`).
//!
//! Everything comes from files in the project: the directories they
//! are looked for in are the [`find`] module's, the `AGENTS.md` files
//! are read in order behind their headers, and the skills are listed,
//! not read. Nothing here runs a `git` command, and nothing reads a
//! variable of the machine: the working directory is handed in.
#![warn(missing_docs)]

pub mod agents_md;
pub mod find;
pub mod skills;

#[cfg(test)]
mod testdir;
