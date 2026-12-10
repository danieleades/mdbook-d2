use std::process::Command;

fn git(args: &[&str]) -> String {
    Command::new("git")
        .arg("--git-dir=.git")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn main() {
    // " (sha date)" like `cargo --version`; empty when not built from a git checkout.
    let info = git(&["log", "-1", "--format= (%h %cs)"]);
    println!("cargo:rustc-env=GIT_INFO={info}");
    // The reflog changes whenever HEAD moves.
    let reflog = git(&["rev-parse", "--git-path", "logs/HEAD"]);
    println!("cargo:rerun-if-changed={reflog}");
}
