use std::process::Command;

fn main() {
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .env("TZ", "UTC")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    // Worktrees that share one CARGO_TARGET_DIR share this script's last run, and its
    // rerun-if-changed paths point into whichever checkout ran it last. The build scripts pass the
    // commit in, so a new commit always reruns this.
    println!("cargo:rerun-if-env-changed=TEAMS_BUILD_COMMIT");
    let commit = std::env::var("TEAMS_BUILD_COMMIT")
        .ok()
        .filter(|commit| !commit.is_empty())
        .or_else(|| git(&["rev-parse", "--short", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_owned());
    let stamped_revision = if commit == "unknown" { "HEAD" } else { &commit };
    let timestamp = git(&[
        "log",
        "-1",
        stamped_revision,
        "--format=%cd",
        "--date=format-local:%Y%m%dT%H%M%SZ",
    ])
    .unwrap_or_else(|| chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string());
    println!("cargo:rustc-env=TEAMS_BUILD_VERSION={commit}-{timestamp}");
    println!("cargo:rerun-if-env-changed=GITHUB_REF_NAME");
    println!("cargo:rerun-if-env-changed=GITHUB_REF_TYPE");
    println!("cargo:rerun-if-env-changed=TEAMS_RELEASE_PUBLIC_KEY");
    let release_tag = std::env::var("GITHUB_REF_NAME")
        .ok()
        .filter(|_| std::env::var("GITHUB_REF_TYPE").as_deref() == Ok("tag"))
        .filter(|tag| tag.starts_with('v'));
    if let Some(tag) = &release_tag {
        println!("cargo:rustc-env=TEAMS_RELEASE_TAG={tag}");
    }
    // Rerun only when HEAD moves, so an unchanged tree does not recompile the whole app crate.
    if let Some(head) = git(&["rev-parse", "--path-format=absolute", "--git-path", "HEAD"]) {
        println!("cargo:rerun-if-changed={head}");
    }
    if let Some(reference) = git(&["symbolic-ref", "-q", "HEAD"]).and_then(|reference| {
        git(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            &reference,
        ])
    }) {
        println!("cargo:rerun-if-changed={reference}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/icon/teams-fast.ico");
        println!("cargo:rerun-if-changed=assets/icon/app.rc");
        let version = release_tag
            .as_deref()
            .map_or(env!("CARGO_PKG_VERSION"), |tag| &tag[1..]);
        let numbers = version
            .split('-')
            .next()
            .unwrap_or_default()
            .replace('.', ",");
        let macros = [
            format!("APP_VERSION=\"{version}\""),
            format!("APP_VERSION_NUMBERS={numbers},0"),
        ];
        embed_resource::compile("assets/icon/app.rc", &macros)
            .manifest_optional()
            .unwrap();
        build_console_starter();
    }
    println!("cargo:rerun-if-changed=build.rs");
}

/// Compiles `starter/teams.rs` to the small console program that `src/console_starter.rs` embeds.
fn build_console_starter() {
    let variable = |name: &str| std::env::var(name).unwrap_or_default();
    println!("cargo:rerun-if-changed=starter/teams.rs");
    println!("cargo:rerun-if-changed=../command-line/src/words.rs");
    let mut rustc = Command::new(variable("RUSTC"));
    rustc
        .args(["--edition", "2024", "--crate-name", "teams_starter"])
        .args(["--target", &variable("TARGET")])
        .args(["-Copt-level=s", "-Cpanic=abort", "-Cstrip=symbols"])
        .args(["-Ctarget-feature=+crt-static"]);
    if let Ok(linker) = std::env::var("RUSTC_LINKER") {
        rustc.arg(format!("-Clinker={linker}"));
    }
    let flags = variable("CARGO_ENCODED_RUSTFLAGS");
    rustc.args(flags.split('\u{1f}').filter(|flag| !flag.is_empty()));
    let status = rustc
        .arg("-o")
        .arg(std::path::Path::new(&variable("OUT_DIR")).join("teams.com"))
        .arg("starter/teams.rs")
        .status()
        .expect("rustc runs");
    assert!(status.success(), "the console starter does not compile");
}
