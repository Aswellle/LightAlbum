fn main() {
    link_macos_clang_rt();
    tauri_build::build()
}

/// macOS 上 ort-sys 的预编译 ONNX Runtime 静态库含 CoreML 目标文件，引用
/// `___isPlatformVersionAtLeast`。Release 开启 LTO 后 Rust 标准库提供的弱符号会被裁掉，
/// 而 rustc 默认不链接 compiler-rt，最终链接失败（rust-lang/rust#164915）。
/// 显式链接 clang 自带的 `libclang_rt.osx.a` 提供该符号。
fn link_macos_clang_rt() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=CC_aarch64_apple_darwin");
    println!("cargo:rerun-if-env-changed=CC_x86_64_apple_darwin");

    let mut compilers = Vec::new();
    for var in ["CC_aarch64_apple_darwin", "CC_x86_64_apple_darwin", "CC"] {
        if let Ok(value) = std::env::var(var) {
            if let Some(first) = value.split_whitespace().next() {
                if !first.is_empty() {
                    compilers.push(first.to_string());
                }
            }
        }
    }
    compilers.push("clang".to_string());
    compilers.push("/usr/bin/clang".to_string());

    for compiler in &compilers {
        let Ok(output) = std::process::Command::new(compiler)
            .arg("--print-resource-dir")
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let resource_dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if resource_dir.is_empty() {
            continue;
        }
        let lib_dir = std::path::Path::new(&resource_dir)
            .join("lib")
            .join("darwin");
        if lib_dir.join("libclang_rt.osx.a").is_file() {
            println!("cargo:rustc-link-search=native={}", lib_dir.display());
            println!("cargo:rustc-link-lib=static=clang_rt.osx");
            return;
        }
    }

    println!(
        "cargo:warning=libclang_rt.osx.a not found; macOS link may fail with ___isPlatformVersionAtLeast"
    );
}
