use std::{env, path::Path, process::Command};

fn rev(dir: &Path, name: &str) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(["rev-parse", "--verify", name]).output().expect("git required for Matsuri build provenance");
    assert!(out.status.success(), "missing revision {name} in {}", dir.display());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn main() {
    // ---------------------------------------------------------------------
    // 构建标识注入（无条件，先于任何 return）
    //
    // 版本号三处对齐（数值不在这里写死，避免升版漏改）：
    //   外部  Cargo.toml version            → 唯一来源
    //   内置  env!("CARGO_PKG_VERSION")     → /health 的 "version"
    //   构建  env!("URA_BUILD")             → /health 的 "build"、/debug/unified
    //
    // 这里把 git 短 sha 注入进去，源码里没有 .git（比如 zip 源码包）时回退 "dev"，
    // 绝不 panic —— 日志/版本信息不该成为构建失败的原因。
    // ---------------------------------------------------------------------
    let build = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "dev".to_string());
    println!("cargo:rustc-env=URA_BUILD={build}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/lib.rs");

    if env::var_os("CARGO_FEATURE_MATSURI").is_none() { return; }
    let root = Path::new("../vendor/matsuri");
    // Source archives used outside CI may not carry Git metadata.
    if !root.join(".git").exists() && env::var_os("GITHUB_ACTIONS").is_none() { return; }
    let ai = rev(root, "HEAD");
    let engine = rev(&root.join("umaai_next"), "HEAD");
    let expected = rev(root, "HEAD:umaai_next");
    assert_eq!(engine, expected, "engine checkout differs from the revision selected by Matsuri");
    println!("cargo:warning=SO embedded AI: umaai-matsuri={ai} umaai-next={engine}");
    if let Some(path) = env::var_os("GITHUB_STEP_SUMMARY") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(path).expect("open Actions summary");
        writeln!(f, "Embedded AI sources: `umaai-matsuri@{ai}` / `umaai-next@{engine}`").expect("write Actions summary");
    }
}