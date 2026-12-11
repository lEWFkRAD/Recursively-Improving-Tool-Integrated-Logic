use flate2::write::GzEncoder;
use flate2::Compression;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn emit_git_env(manifest_dir: &Path) {
    let mut cur = Some(manifest_dir);
    while let Some(dir) = cur {
        let dot_git = dir.join(".git");
        let git_dir = if dot_git.is_dir() {
            Some(dot_git)
        } else if dot_git.is_file() {
            std::fs::read_to_string(&dot_git)
                .ok()
                .and_then(|t| t.trim().strip_prefix("gitdir:").map(|r| {
                    let p = PathBuf::from(r.trim());
                    if p.is_absolute() { p } else { dir.join(p) }
                }))
        } else {
            None
        };
        if let Some(gd) = git_dir {
            let head = gd.join("HEAD");
            println!("cargo:rerun-if-changed={}", head.display());
            if let Ok(head_text) = std::fs::read_to_string(&head) {
                if let Some(ref_path) = head_text.trim().strip_prefix("ref:") {
                    let rf = gd.join(ref_path.trim());
                    if rf.exists() {
                        println!("cargo:rerun-if-changed={}", rf.display());
                    }
                }
            }
            let packed = gd.join("packed-refs");
            if packed.exists() {
                println!("cargo:rerun-if-changed={}", packed.display());
            }
            break;
        }
        cur = dir.parent();
    }

    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(manifest_dir)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    };
    println!("cargo:rustc-env=MODESTY_BUILD_GIT_SHA={}", git(&["rev-parse", "--short", "HEAD"]));
    println!("cargo:rustc-env=MODESTY_BUILD_COMMIT_AT={}", git(&["show", "-s", "--format=%cI", "HEAD"]));
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    emit_git_env(&manifest_dir);

    println!("cargo:rerun-if-changed=assets/web_ui.html");
    let html = std::fs::read("assets/web_ui.html").expect("failed to read assets/web_ui.html");
    let mut enc = GzEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&html).expect("gzip encode failed");
    let gz = enc.finish().expect("gzip finish failed");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
    std::fs::write(out_dir.join("web_ui.html.gz"), gz).expect("failed to write web_ui.html.gz");
}
