//! Feature `paper`: builds the Paper plugin bridge (`PatchBukkit`, a native WIT plugin from the
//! `patchbukkit` repository next to this one) and hands its library to `src/paper.rs`, which
//! carries it inside the `luxurious` executable.
//!
//! `PatchBukkit` stays a library of its own: it keeps its own copy of Tokio, `tracing` and the
//! WIT guest runtime behind the native WIT boundary, exactly as when it is loaded from the
//! plugin folder, so the built-in bridge behaves like the separate one.
//!
//! When the `patchbukkit` checkout or its Java jar is missing, the build goes on without the
//! bridge (a `cargo::warning` says so, and the server logs an error if it finds Paper plugin jars
//! it cannot run). Release builds set `LUXURIOUS_PAPER_REQUIRED=1` (see
//! `tools/build-luxurious.sh`) to make a missing bridge a build error instead.
//!
//! - `LUXURIOUS_PAPER_DLL=<file>`: use this already built library instead of building one.
//! - `LUXURIOUS_PATCHBUKKIT_DIR=<dir>`: `PatchBukkit`'s Rust crate (default
//!   `../../../patchbukkit/rust` from this crate). Its `java/` jar must be built first
//!   (`gradlew jar`, see `patchbukkit/build.sh`).
//! - `LUXURIOUS_PAPER_REQUIRED=1`: fail instead of building without the bridge.
//!
//! The bridge is built with `PatchBukkit`'s own `[profile.*]` settings for the profile of this
//! build (`dev`, `release`, or a custom profile `PatchBukkit` also defines; other custom profiles
//! use `release`), plus the `CARGO_PROFILE_*` and `CARGO_BUILD_RUSTFLAGS` variables of the
//! environment.
#![allow(
    clippy::print_stdout,
    reason = "cargo reads the build script instructions from stdout"
)]

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::SystemTime,
};

/// Set (as `cfg(luxurious_paper_bridge)`) when the library was built and is carried.
const BRIDGE_CFG: &str = "luxurious_paper_bridge";

fn main() -> Result<(), String> {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=LUXURIOUS_PAPER_DLL");
    println!("cargo::rerun-if-env-changed=LUXURIOUS_PATCHBUKKIT_DIR");
    println!("cargo::rerun-if-env-changed=LUXURIOUS_PAPER_REQUIRED");
    println!("cargo::rustc-check-cfg=cfg({BRIDGE_CFG})");
    if env::var_os("CARGO_FEATURE_PAPER").is_none() {
        return Ok(());
    }
    let required =
        env::var_os("LUXURIOUS_PAPER_REQUIRED").is_some_and(|v| !v.is_empty() && v != "0");
    let library = match env::var_os("LUXURIOUS_PAPER_DLL") {
        Some(path) => PathBuf::from(path),
        None => match build_patchbukkit()? {
            Ok(library) => library,
            Err(missing) if required => {
                return Err(format!("{missing} (LUXURIOUS_PAPER_REQUIRED is set)"));
            }
            Err(missing) => {
                println!(
                    "cargo::warning=building luxurious WITHOUT the Paper plugin bridge: {missing}"
                );
                return Ok(());
            }
        },
    };
    if !library.is_file() {
        return Err(format!(
            "the Paper plugin bridge library {} does not exist",
            library.display()
        ));
    }
    println!("cargo::rerun-if-changed={}", library.display());
    println!(
        "cargo::rustc-env=LUXURIOUS_PAPER_BRIDGE={}",
        library.display()
    );
    println!("cargo::rustc-cfg={BRIDGE_CFG}");
    Ok(())
}

fn var(name: &str) -> Result<String, String> {
    env::var(name).map_err(|e| format!("{name}: {e}"))
}

/// The newest modification time of the files under `path` (the file itself for a file).
fn newest(path: &Path) -> Option<SystemTime> {
    let meta = fs::metadata(path).ok()?;
    if meta.is_file() {
        return meta.modified().ok();
    }
    fs::read_dir(path)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| newest(&entry.path()))
        .max()
}

/// Builds `PatchBukkit`'s `cdylib` with the same profile and target into `<target dir>/paper-bridge`
/// and returns the library. The inner `Err` says what is missing to build it (the checkout or
/// the Java jar); the outer one is a failed build.
fn build_patchbukkit() -> Result<Result<PathBuf, String>, String> {
    let manifest_dir = PathBuf::from(var("CARGO_MANIFEST_DIR")?);
    let crate_dir = env::var_os("LUXURIOUS_PATCHBUKKIT_DIR").map_or_else(
        || manifest_dir.join("../../../patchbukkit/rust"),
        PathBuf::from,
    );
    let manifest = crate_dir.join("Cargo.toml");
    if !manifest.is_file() {
        // Not watched (a missing path would re-run this script on every build): after checking
        // out patchbukkit, touch this build.rs or set LUXURIOUS_PAPER_REQUIRED
        return Ok(Err(format!(
            "{} is missing. Check out the patchbukkit repository next to pumpkin (then touch \
             crates/pumpkin/build.rs), or set LUXURIOUS_PATCHBUKKIT_DIR or LUXURIOUS_PAPER_DLL",
            crate_dir.display()
        )));
    }
    if let Err(missing) = check_java(&crate_dir) {
        return Ok(Err(missing));
    }
    for input in [
        "src",
        "build",
        "Cargo.toml",
        "Cargo.lock",
        "resources",
        "../java/patchbukkit/build/libs/patchbukkit.jar",
        "../../pumpkin/crates/pumpkin-plugin-wit/v0.2",
    ] {
        println!(
            "cargo::rerun-if-changed={}",
            crate_dir.join(input).display()
        );
    }

    // OUT_DIR is <target dir>[/<triple>]/<profile dir>/build/<package>[/<hash>]/out (the layout
    // differs between cargo versions); the bridge gets its own target directory next to the
    // profiles, shared by them
    let out_dir = PathBuf::from(var("OUT_DIR")?);
    let profile_dir = out_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent);
    let target_dir = profile_dir.and_then(Path::parent).map_or_else(
        || out_dir.join("paper-bridge"),
        |root| root.join("paper-bridge"),
    );
    let (profile, library_dir) = profile(profile_dir, &manifest)?;

    let target = var("TARGET")?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .arg("build")
        .arg("--lib")
        .arg("--locked")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--profile")
        .arg(&profile);
    let cross = target != var("HOST")?;
    if cross {
        command.arg("--target").arg(&target);
    }
    clean_environment(&mut command);
    // Anything on stdout would be read as build script instructions
    command.stdout(Stdio::from(std::io::stderr()));
    let status = command
        .status()
        .map_err(|e| format!("could not run cargo to build PatchBukkit: {e}"))?;
    if !status.success() {
        return Err(format!(
            "building PatchBukkit ({}) failed: {status}",
            manifest.display()
        ));
    }

    let mut library = target_dir;
    if cross {
        library.push(&target);
    }
    library.push(library_dir);
    library.push(library_name(&var("CARGO_CFG_TARGET_OS")?));
    Ok(Ok(library))
}

/// Checks `PatchBukkit`'s Java jar next to `crate_dir`: `Err` says that it is missing; a jar
/// older than its sources gets a warning.
fn check_java(crate_dir: &Path) -> Result<(), String> {
    let java = crate_dir.join("../java");
    let jar = java.join("patchbukkit/build/libs/patchbukkit.jar");
    // What the jar is made from: a newer file means `gradlew jar` was not run after a change
    let java_inputs = [
        java.join("patchbukkit/src"),
        java.join("patchbukkit/build.gradle.kts"),
        java.join("settings.gradle.kts"),
        java.join("gradle.properties"),
        java.join("protoc-gen-ffi/src"),
        crate_dir.join("../proto"),
    ];
    for input in &java_inputs {
        if input.exists() {
            println!("cargo::rerun-if-changed={}", input.display());
        }
    }
    if !jar.is_file() {
        // Watched through the folder gradle writes it into, or the project folder before that
        let watch = [
            java.join("patchbukkit/build/libs"),
            java.join("patchbukkit"),
        ]
        .into_iter()
        .find(|dir| dir.is_dir());
        if let Some(dir) = watch {
            println!("cargo::rerun-if-changed={}", dir.display());
        }
        return Err(format!(
            "{} is missing; build PatchBukkit's Java part first (`./gradlew jar` in \
             patchbukkit/java, patchbukkit/build.sh, or tools/build-luxurious.sh)",
            jar.display()
        ));
    }
    let jar_time = fs::metadata(&jar).and_then(|m| m.modified()).ok();
    if let Some(stale) = java_inputs.iter().find(|input| {
        newest(input).is_some_and(|time| jar_time.is_some_and(|jar_time| time > jar_time))
    }) {
        println!(
            "cargo::warning=the Paper bridge jar {} is older than {}: run `./gradlew jar` in \
             patchbukkit/java (or tools/build-luxurious.sh), or the executable carries the old \
             Java code",
            jar.display(),
            stale.display()
        );
    }
    Ok(())
}

/// The cargo profile and its output folder for the bridge. The profile of this build is read
/// from its output folder `profile_dir` (`debug` for dev and test, `release` for release and
/// bench); a custom profile that `PatchBukkit` does not define falls back to `release` or `dev`.
fn profile(profile_dir: Option<&Path>, manifest: &Path) -> Result<(String, String), String> {
    let profile_dir_name = profile_dir
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .map_or_else(|| var("PROFILE"), |name| Ok(name.to_owned()))?;
    Ok(match profile_dir_name.as_str() {
        "debug" => ("dev".to_owned(), "debug".to_owned()),
        "release" => ("release".to_owned(), "release".to_owned()),
        custom => {
            let manifest_text = fs::read_to_string(manifest).unwrap_or_default();
            if manifest_text.contains(&format!("[profile.{custom}]")) {
                (custom.to_owned(), custom.to_owned())
            } else if var("PROFILE")? == "release" {
                ("release".to_owned(), "release".to_owned())
            } else {
                ("dev".to_owned(), "debug".to_owned())
            }
        }
    })
}

fn library_name(target_os: &str) -> &'static str {
    match target_os {
        "windows" => "patchbukkit.dll",
        "macos" | "ios" => "libpatchbukkit.dylib",
        _ => "libpatchbukkit.so",
    }
}

/// The nested cargo gets the user's settings, not those cargo set for this package's build
/// script (its flags, features, output directory, or the clippy driver of `cargo clippy`).
/// The user's `CARGO_PROFILE_*`, `CARGO_BUILD_RUSTFLAGS` and `CARGO_TARGET_<triple>_*` stay
/// (`CARGO_TARGET_DIR` is overridden by `--target-dir`).
fn clean_environment(command: &mut Command) {
    const KEEP: [&str; 11] = [
        "CARGO_HOME",
        "CARGO_MAKEFLAGS",
        "CARGO_BUILD_JOBS",
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_INCREMENTAL",
        "CARGO_NET_",
        "CARGO_HTTP_",
        "CARGO_REGISTR",
        "CARGO_TERM_",
        "CARGO_PROFILE_",
        "CARGO_TARGET_",
    ];
    for (key, _) in env::vars_os() {
        let Some(key) = key.to_str() else {
            continue;
        };
        let cargo_set = key.starts_with("CARGO_") && !KEEP.iter().any(|k| key.starts_with(k));
        let build_script = matches!(
            key,
            "OUT_DIR"
                | "TARGET"
                | "HOST"
                | "OPT_LEVEL"
                | "PROFILE"
                | "DEBUG"
                | "NUM_JOBS"
                | "RUSTC_WORKSPACE_WRAPPER"
                | "CLIPPY_ARGS"
                | "CLIPPY_CONF_DIR"
        );
        if cargo_set || build_script {
            command.env_remove(key);
        }
    }
}
