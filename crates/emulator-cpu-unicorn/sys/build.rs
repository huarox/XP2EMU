use std::path::PathBuf;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("emscripten") {
        let directory = std::env::var("CAMERA_UNICORN_STATIC_DIR")
            .expect("CAMERA_UNICORN_STATIC_DIR must name the Emscripten Unicorn build");
        println!("cargo:rustc-link-search=native={directory}");
        for name in ["unicorn", "arm-softmmu", "unicorn-common"] {
            println!("cargo:rustc-link-lib=static={name}");
            println!("cargo:rerun-if-changed={directory}/lib{name}.a");
        }
        println!("cargo:rerun-if-env-changed=CAMERA_UNICORN_STATIC_DIR");
        return;
    }
    let source = PathBuf::from("../vendor/unicorn");
    if !source.join("CMakeLists.txt").is_file() {
        panic!(
            "the pinned Unicorn source submodule is not initialized: run `git submodule update --init --recursive`"
        );
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        apply_msvc_patch(&source);
    }

    let mut config = cmake::Config::new(source);
    config
        // A compiler-path change makes CMake discard its cache and rerun
        // configuration without our -D options. Start fresh so the selected
        // architectures survive toolchain changes in a reused Cargo directory.
        .configure_arg("--fresh")
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("UNICORN_LEGACY_STATIC_ARCHIVE", "ON")
        .define("UNICORN_ARCH", "arm;aarch64")
        .define("UNICORN_TCG_INTERPRETER", "OFF")
        .define("UNICORN_BUILD_TESTS", "OFF")
        .define("UNICORN_INSTALL", "OFF")
        .define("UNICORN_FUZZ", "OFF")
        .build_target("unicorn_archive");
    let output = config.build();
    let cache = std::fs::read_to_string(output.join("build/CMakeCache.txt"))
        .expect("read configured Unicorn architecture");
    assert!(
        cache.lines().any(|line| {
            line.starts_with("UNICORN_ARCH:")
                && line
                    .split_once('=')
                    .is_some_and(|(_, value)| value == "arm;aarch64")
        }),
        "Unicorn must be configured for ARM and AArch64"
    );

    println!(
        "cargo:rustc-link-search=native={}",
        output.join("build").display()
    );
    // Multi-configuration generators (Visual Studio) put the archive in a
    // per-configuration directory under build/.
    for configuration in ["Release", "RelWithDebInfo", "Debug"] {
        let directory = output.join("build").join(configuration);
        if directory.is_dir() {
            println!("cargo:rustc-link-search=native={}", directory.display());
        }
    }
    println!("cargo:rustc-link-lib=static=unicorn");
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env != "msvc" {
        println!("cargo:rustc-link-lib=m");
        println!("cargo:rustc-link-lib=pthread");
    }
    println!("cargo:rerun-if-changed=../vendor/unicorn");
    println!("cargo:rerun-if-changed=../patches/unicorn-msvc.patch");
}

/// The pinned Unicorn uses the GCC atomic builtins `__atomic_fetch_or` and
/// `__atomic_load_n`, which MSVC lacks. `patches/unicorn-msvc.patch` maps them
/// to `_InterlockedOr64` and a volatile load with `_ReadWriteBarrier()` under
/// `_MSC_VER` only, so other compilers build the same code as before. It is
/// applied to the submodule's working tree once; an already patched tree is
/// left alone.
fn apply_msvc_patch(source: &std::path::Path) {
    let uc = std::fs::read_to_string(source.join("uc.c")).expect("read Unicorn uc.c");
    if uc.contains("UC_ATOMIC_LOAD_ACQUIRE") {
        return;
    }
    let patch = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../patches/unicorn-msvc.patch");
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(source)
        .args(["apply", "--whitespace=nowarn"])
        .arg(&patch)
        .status();
    match status {
        Ok(s) if s.success() => {}
        _ => panic!(
            "could not apply {} to the Unicorn submodule; apply it by hand with \
             `git -C crates/emulator-cpu-unicorn/vendor/unicorn apply {}`",
            patch.display(),
            patch.display()
        ),
    }
}
