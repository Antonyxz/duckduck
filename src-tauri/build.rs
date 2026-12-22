fn main() {
    // 更换 icons/ 下的图标后必须重跑构建脚本，重新生成嵌入 exe 的 Windows 资源
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build()
}
