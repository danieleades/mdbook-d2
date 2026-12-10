use std::process::Command;

fn main() {
    // " (sha date)" like `cargo --version`; empty when not built from a git checkout.
    let git = Command::new("git")
        .args(["--git-dir=.git", "log", "-1", "--format= (%h %cs)"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    println!("cargo:rustc-env=GIT_INFO={git}");
}
