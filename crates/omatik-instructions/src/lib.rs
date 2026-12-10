//! Decides what the model is told in front of the prompt: `AGENTS.md`
//! files and skills, dropped into a project as plain files. Fills the
//! core's `Instructions` slot (`omatik_core::adapter::Instructions`).
//!
//! Everything comes from files in the project: the directories they
//! are looked for in are the [`find`] module's, the `AGENTS.md` files
//! are read in order behind their headers, and the skills are listed,
//! not read. Nothing here runs a `git` command, and nothing reads a
//! variable of the machine: the working directory is handed in.
//!
//! The system text, in a fixed order: the base text, then the
//! `AGENTS.md` files, the top one first, then the skills list. With
//! nothing found, the base text alone. The files are read on a
//! blocking thread, so the thread the core's loop runs on is not held
//! up by a slow disk: the future of [`ProjectInstructions`] is polled
//! inside a tokio 1.x runtime. Polled outside one, it panics.
#![warn(missing_docs)]

use std::path::{Path, PathBuf};

use omatik_core::adapter::Instructions;
use omatik_core::prelude::BoxFut;

pub mod agents_md;
pub mod find;
pub mod skills;

#[cfg(test)]
mod testdir;

/// The base text the model is told in front of the prompt, before any
/// project instructions. The draft wording of the instructions spec.
pub const BASE_TEXT: &str = "You are omatik, an agent that works in a shell. You have four tools: \
read_file, write_file, edit_file and shell. Read a file before you change it. \
Do what was asked, then stop. Project instructions may follow; follow them.";

/// The instructions piece of one working directory: it looks from the
/// root of the repository the directory is in down to the directory
/// itself, and hands the base text, the `AGENTS.md` files and the
/// skills list over as the system text. The piece never answers with
/// no text: with nothing found, and when the blocking read could not
/// be had, the base text alone.
#[derive(Debug)]
pub struct ProjectInstructions {
    working_directory: PathBuf,
}

impl ProjectInstructions {
    /// The piece over one working directory. The directory is
    /// absolute, as `current_dir` gives it; the cli never hands a
    /// relative one. A relative one is walked at most up to the
    /// directory the process is in: a relative path has no ancestors
    /// above that.
    pub fn new(working_directory: PathBuf) -> Self {
        Self { working_directory }
    }
}

impl Instructions for ProjectInstructions {
    fn system_text(&self) -> BoxFut<'static, Option<String>> {
        let working_directory = self.working_directory.clone();
        // The files are read on a blocking thread: the loop the core
        // runs on waits on this future, and a slow disk must not hold
        // it up (SPEC-instructions.md, task in-4).
        Box::pin(async move {
            // The join cannot fail: `compose` does not panic, and
            // nothing cancels the task. No test can reach the failure,
            // and this line is the written limit: if it ever came, the
            // base text alone goes out, never no text at all.
            Some(
                tokio::task::spawn_blocking(move || compose(&working_directory))
                    .await
                    .unwrap_or_else(|_| BASE_TEXT.to_owned()),
            )
        })
    }
}

/// The system text of one working directory: the base text, then one
/// piece per `AGENTS.md`, then one line per skill. With no files
/// found, the base text alone.
fn compose(working_directory: &Path) -> String {
    let directories = find::directories(working_directory);
    let files = agents_md::read(&directories);
    let skills = skills::list(&directories);
    if files.is_empty() && skills.is_empty() {
        return BASE_TEXT.to_owned();
    }
    let mut text = String::from(BASE_TEXT);
    for piece in &files {
        text.push_str("\n\n");
        text.push_str(piece);
    }
    for line in &skills {
        text.push_str("\n\n");
        text.push_str(line);
    }
    text
}

pub mod prelude {
    //! The items a user of `omatik-instructions` almost always names.

    pub use crate::BASE_TEXT;
    pub use crate::ProjectInstructions;
}

#[cfg(test)]
mod tests {
    use super::{BASE_TEXT, ProjectInstructions};
    use crate::testdir::TestDir;
    use omatik_core::adapter::Instructions;
    use std::future::Future;

    /// Runs one future of a test that brings no runtime of its own.
    /// The blocking reads need no drivers of the runtime, so none are
    /// switched on.
    fn wait<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("the test runtime builds")
            .block_on(future)
    }

    /// Writes `.git` in `root`, so the walk of any directory below
    /// stops there and reads nothing of the checkout this test runs
    /// in, which has its own `AGENTS.md` and skills above.
    fn a_root(dir: &TestDir) -> std::path::PathBuf {
        let root = dir.file("root");
        std::fs::create_dir_all(&root).expect("the test's root is made");
        std::fs::write(root.join(".git"), "gitdir: elsewhere\n").expect("the .git file is written");
        root
    }

    /// Writes `.agents/skills/<name>/SKILL.md` under `root`, with a
    /// front matter naming the skill.
    fn a_skill(root: &std::path::Path, name: &str, description: &str) -> std::path::PathBuf {
        let directory = root.join(".agents").join("skills").join(name);
        std::fs::create_dir_all(&directory).expect("the skill's directory is made");
        let file = directory.join("SKILL.md");
        std::fs::write(
            &file,
            format!("---\nname: {name}\ndescription: {description}\n---\n\nbody\n"),
        )
        .expect("the skill's file is written");
        file
    }

    /// Nothing found gives the base text alone: no `AGENTS.md`, no
    /// skills in the root the walk stops at. The piece is held as
    /// `dyn Instructions`, the way the core holds it.
    #[test]
    fn nothing_found_gives_the_base_text_alone() {
        let dir = TestDir::new();
        let root = a_root(&dir);
        let piece: Box<dyn Instructions> = Box::new(ProjectInstructions::new(root.clone()));
        let text = wait(piece.system_text());
        assert_eq!(
            text,
            Some(BASE_TEXT.to_owned()),
            "the base text alone: {text:?}"
        );
    }

    /// One `AGENTS.md` gives the base text, then its text under its
    /// header; the order is fixed: base text, the files the top one
    /// first, then the skills, one line each.
    #[test]
    fn the_order_is_base_text_then_the_files_top_first_then_the_skills() {
        let dir = TestDir::new();
        let root = a_root(&dir);
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).expect("the sub directory is made");
        let root_agents = root.join("AGENTS.md");
        let sub_agents = sub.join("AGENTS.md");
        std::fs::write(&root_agents, "the root's text\n").expect("the root file is written");
        std::fs::write(&sub_agents, "the sub's text\n").expect("the sub file is written");
        let alpha = a_skill(&root, "alpha", "the first skill.");
        let beta = a_skill(&root, "beta", "the second skill.");

        let piece = ProjectInstructions::new(sub.clone());
        assert_eq!(
            wait(piece.system_text()),
            Some(format!(
                "{BASE_TEXT}\n\n# From: {}\nthe root's text\n\n\n# From: {}\nthe sub's \
                 text\n\n\n- alpha: the first skill. ({})\n\n- beta: the second skill. ({})",
                root_agents.display(),
                sub_agents.display(),
                alpha.display(),
                beta.display(),
            )),
            "the fixed order: base text, files top first, skills"
        );
    }

    /// One test through the piece as the core holds it: three
    /// `AGENTS.md` files, the top one first; a skill at the root; and
    /// a word from above the root that never comes, whatever sits
    /// above the root on the disk.
    #[test]
    fn the_piece_holds_the_order_and_the_boundary_over_real_files() {
        let dir = TestDir::new();
        let above = dir.file("above");
        let root = above.join("root");
        let between = root.join("between");
        let working = between.join("working");
        std::fs::create_dir_all(&working).expect("the directories are made");
        std::fs::write(root.join(".git"), "gitdir: elsewhere\n").expect("the .git file is written");
        let root_agents = root.join("AGENTS.md");
        let between_agents = between.join("AGENTS.md");
        let working_agents = working.join("AGENTS.md");
        std::fs::write(&root_agents, "the root's text\n").expect("the root file is written");
        std::fs::write(&between_agents, "the between's text\n")
            .expect("the between file is written");
        std::fs::write(&working_agents, "the working's text\n")
            .expect("the working file is written");
        std::fs::write(above.join("AGENTS.md"), "the word from above\n")
            .expect("the file above is written");
        let skill = a_skill(&root, "root-skill", "the skill at the root.");

        let piece: Box<dyn Instructions> = Box::new(ProjectInstructions::new(working.clone()));
        let text = wait(piece.system_text()).expect("the piece always answers");
        assert_eq!(
            text,
            format!(
                "{BASE_TEXT}\n\n# From: {}\nthe root's text\n\n\n# From: {}\nthe between's \
                 text\n\n\n# From: {}\nthe working's text\n\n\n- root-skill: the skill at \
                 the root. ({})",
                root_agents.display(),
                between_agents.display(),
                working_agents.display(),
                skill.display(),
            ),
            "the order top first, the skill last, and the boundary at the root"
        );
        assert!(
            !text.contains("the word from above"),
            "nothing above the root: {text:?}"
        );
    }
}
