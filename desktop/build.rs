fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" {
        link_clang_rt_osx();
    }
    if target_os != "windows" {
        return;
    }
    // gpui-pre-windows 以资源 ID 1 加载 exe 图标作为窗口类图标,
    // 因此这里必须把图标嵌为 ID 1(任务栏/标题栏图标来源)。
    let res_dir = std::path::Path::new("assets/icons");
    println!("cargo:rerun-if-changed=assets/icons/app.rc");
    println!("cargo:rerun-if-changed=assets/icons/icon.ico");
    let _ = embed_resource::compile(res_dir.join("app.rc"), embed_resource::ParamsIncludeDirs([res_dir]));
}
/// 预编译 FFmpeg 的 VideoToolbox 硬件上下文用到了 clang 的可用性检查
/// (`___isPlatformVersionAtLeast`),该符号由 libclang_rt.osx.a 提供。
fn link_clang_rt_osx() {
    let Ok(output) = std::process::Command::new("clang")
        .arg("-print-resource-dir")
        .output()
    else {
        return;
    };
    let resource_dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if resource_dir.is_empty() {
        return;
    }
    let archive = std::path::Path::new(&resource_dir).join("lib/darwin/libclang_rt.osx.a");
    if archive.exists() {
        println!("cargo:rustc-link-arg={}", archive.display());
    } else {
        println!("cargo:warning=libclang_rt.osx.a 未找到: {}", archive.display());
    }
}
