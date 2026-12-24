// 构建脚本：在 Windows(MSVC) 下把 assets\app.rc（应用图标 + 版本信息）编译成 .res 并链接进 sculta-monitor.exe。
// 非 Windows 或找不到 rc.exe 时给出警告并跳过（不影响编译；窗口图标仍由 CPUI 的 Options::icon 在运行时设置）。
use std::path::PathBuf;
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("RC") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    // PATH 里的 rc.exe
    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    // Windows Kits 10：取版本号最高的 x64\rc.exe（其次是 x86）
    let kits = std::env::var("ProgramFiles(x86)")
        .or_else(|_| std::env::var("ProgramFiles"))
        .unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    let bin = PathBuf::from(kits).join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&bin)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    versions.sort();
    for v in versions.into_iter().rev() {
        for arch in ["x64", "x86"] {
            let cand = v.join(arch).join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=../../assets/app.rc");
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-env-changed=RC");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env != "msvc" {
        println!("cargo:warning=当前 windows 目标不是 MSVC（{target_env}），跳过 exe 图标资源嵌入");
        return;
    }

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets = manifest.join("..").join("..").join("assets");
    let Some(rc_exe) = find_rc() else {
        println!("cargo:warning=未找到 rc.exe（Windows SDK），跳过 exe 图标资源嵌入；窗口图标仍由 CPUI 设置");
        return;
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.res");
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&out)
        .arg("app.rc")
        .current_dir(&assets)
        .status();
    match status {
        Ok(s) if s.success() && out.is_file() => {
            // 仅把资源链接进可执行文件（sculta-monitor.exe），不污染库目标
            println!("cargo:rustc-link-arg-bins={}", out.display());
        }
        Ok(s) => println!(
            "cargo:warning=rc.exe 编译 app.rc 失败（退出码 {:?}），跳过 exe 图标嵌入",
            s.code()
        ),
        Err(e) => println!("cargo:warning=无法运行 rc.exe: {e}，跳过 exe 图标嵌入"),
    }
}