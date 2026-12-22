//! Drives the real `rootscript` binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const MEMO_ID: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";
const EXPECTED: &str = "program hello\n\
     callee memo \"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\"\n\
     invoke(memo, [], [u8(72),u8(101),u8(108),u8(108),u8(111),u8(44),u8(32),u8(87),u8(111),u8(114),u8(108),u8(100)])\n\
     accept\n";

/// A scratch copy of the Memo example project, removed on drop.
struct Project {
    root: PathBuf,
}

impl Project {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!("rootscript-cli-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&root);
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/memo");
        std::fs::create_dir_all(root.join("project/idls")).unwrap();
        std::fs::copy(example.join("main.rootscript"), root.join("project/main.rootscript")).unwrap();
        std::fs::copy(example.join("idls/memo.json"), root.join("project/idls/memo.json")).unwrap();
        Project { root }
    }

    /// The project folder, where `main.rootscript` and `idls/` live.
    fn dir(&self) -> PathBuf {
        self.root.join("project")
    }

    fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rootscript")).args(args).current_dir(cwd).env("NO_COLOR", "1").output().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.dir(), args)
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.dir().join(relative)).unwrap()
    }

    fn exists(&self, relative: &str) -> bool {
        self.dir().join(relative).exists()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn compiles_next_to_the_source_by_default() {
    let project = Project::new();
    let output = project.run(&["compile", "main.rootscript"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "Compiled main.rootscript -> main.root\n");
    assert!(output.stdout.is_empty());
    assert_eq!(project.read("main.root"), EXPECTED);
}

#[test]
fn the_output_follows_the_source_not_the_working_directory() {
    let project = Project::new();
    let output = project.run_in(&project.root, &["compile", "project/main.rootscript"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(project.read("main.root"), EXPECTED);
    assert!(!project.root.join("main.root").exists());
}

#[test]
fn out_chooses_the_output_path() {
    let project = Project::new();
    let output = project.run(&["compile", "main.rootscript", "--out", "../out.root"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "Compiled main.rootscript -> ../out.root\n");
    assert_eq!(std::fs::read_to_string(project.root.join("out.root")).unwrap(), EXPECTED);
    assert!(!project.exists("main.root"));
}

#[test]
fn out_dash_writes_to_stdout() {
    let project = Project::new();
    let output = project.run(&["compile", "main.rootscript", "--out", "-"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout), EXPECTED);
    assert_eq!(stderr(&output), "");
    assert!(!project.exists("main.root") && !project.exists("-"));
}

#[test]
fn two_idls_with_the_same_program_id_break_the_build() {
    let project = Project::new();
    std::fs::copy(project.dir().join("idls/memo.json"), project.dir().join("idls/memo-v2.json")).unwrap();
    let output = project.run(&["compile", "main.rootscript"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = stderr(&output);
    assert!(stderr.contains(&format!("error: duplicate program id `{MEMO_ID}`: both `memo-v2.json` and `memo.json` describe it")), "{stderr}");
    assert!(stderr.contains("idls/memo.json"), "{stderr}");
    assert!(stderr.contains("error: could not compile `main.rootscript` (1 error)"), "{stderr}");
    assert!(!project.exists("main.root"));

    // The duplicate is an error even when the source imports nothing.
    std::fs::write(project.dir().join("plain.rootscript"), "program plain\naccept\n").unwrap();
    assert_eq!(project.run(&["compile", "plain.rootscript"]).status.code(), Some(1));
    assert!(!project.exists("plain.root"));
}

#[test]
fn source_errors_are_shown_with_their_location_and_nothing_is_written() {
    let project = Project::new();
    std::fs::write(project.dir().join("main.root"), "stale").unwrap();
    std::fs::write(project.dir().join("main.rootscript"), format!("program hello\nimport memo from \"{MEMO_ID}\"\nmemo.addMemoo(\"Hello\")\naccept\n")).unwrap();
    let output = project.run(&["compile", "main.rootscript"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: program `memo` has no instruction `addMemoo`\n \
         --> main.rootscript:3:6\n  \
         |\n\
         3 | memo.addMemoo(\"Hello\")\n  \
         |      ^^^^^^^^\n  \
         = help: did you mean `addMemo`?\n\
         \n\
         error: could not compile `main.rootscript` (1 error)\n"
    );
    assert_eq!(project.read("main.root"), "stale");
}

#[test]
fn warnings_do_not_stop_the_build() {
    let project = Project::new();
    std::fs::write(project.dir().join("idls/package.json"), "{\"name\": \"not an idl\"}").unwrap();
    let output = project.run(&["compile", "main.rootscript"]);
    assert!(output.status.success());
    let stderr = stderr(&output);
    assert!(stderr.starts_with("warning: ignoring `package.json`: it is neither a Codama nor an Anchor IDL\n"), "{stderr}");
    assert!(stderr.ends_with("Compiled main.rootscript -> main.root (1 warning)\n"), "{stderr}");
    assert_eq!(project.read("main.root"), EXPECTED);
}

#[test]
fn idls_overrides_the_idl_directory() {
    let project = Project::new();
    std::fs::rename(project.dir().join("idls"), project.root.join("elsewhere")).unwrap();
    let output = project.run(&["compile", "main.rootscript"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains(&format!("error: no IDL found for program `{MEMO_ID}`")));

    let output = project.run(&["compile", "main.rootscript", "--idls", "../elsewhere"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(project.read("main.root"), EXPECTED);

    let output = project.run(&["compile", "main.rootscript", "--idls", "../missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "error: `../missing` is not a directory\n");
}

#[test]
fn refuses_bad_inputs() {
    let project = Project::new();
    let output = project.run(&["compile", "nope.rootscript"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).starts_with("error: cannot read `nope.rootscript`: "), "{}", stderr(&output));

    // An input that is already a .root file must not be overwritten by its
    // own output.
    std::fs::write(project.dir().join("main.root"), "program hello\naccept\n").unwrap();
    let output = project.run(&["compile", "main.root"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("the output would overwrite the input `main.root`"), "{}", stderr(&output));
    assert_eq!(project.read("main.root"), "program hello\naccept\n");

    let output = project.run(&["frobnicate"]);
    assert_eq!(output.status.code(), Some(2));
}
