//! 将 `resources/app.ico` 编译为 PE 资源对象并链接进主程序，
//! 使资源管理器 / 任务栏 / Alt+Tab 也能显示高清应用图标。
//! 依赖 MinGW 工具链自带的 windres；未安装时跳过（仅告警，不阻断构建）。

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=resources/app.ico");
    println!("cargo:rerun-if-changed=resources/app.rc");
    println!("cargo:rerun-if-changed=resources/app.manifest");
    println!("cargo:rerun-if-env-changed=WINDRES");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR 未设置"));
    let obj = out_dir.join("app_icon.o");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());
    let target = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "pe-aarch64",
        Ok("x86") => "pe-i386",
        _ => "pe-x86-64",
    };

    let result = Command::new(&windres)
        .current_dir("resources")
        .args(["--input", "app.rc", "--output"])
        .arg(&obj)
        .args(["--output-format=coff", "--target", target])
        .output();

    match result {
        Ok(out) if out.status.success() => {
            println!("cargo:rustc-link-arg-bins={}", obj.display());
        }
        Ok(out) => {
            println!(
                "cargo:warning=windres 嵌入应用图标失败（{}），exe 仍可运行但可能缺少高清图标：{}",
                windres,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Err(e) => {
            println!("cargo:warning=未找到 windres（{e}），跳过 exe 图标资源嵌入");
        }
    }
}
