//! 把岛仔图标作为 RT_GROUP_ICON #1 编进 exe，供 LoadImageW(hInst, 1, ...) 取用。
//! 不引入额外依赖：直接调用 Windows SDK 的 rc.exe，把 .res 交给链接器。

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// 没装 Windows SDK（找不到 rc.exe）时退回 MinGW 的 windres：
/// GNU 工具链本来就用它把 .rc 编成 COFF 资源对象，直接交给链接器即可。
fn find_windres() -> Option<PathBuf> {
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let exe = dir.join("windres.exe");
            if exe.exists() { return Some(exe); }
        }
    }
    for p in [r"D://tools//mingw64//bin//windres.exe", r"C://Program Files (x86)//Dev-Cpp//MinGW64//bin//windres.exe"] {
        let exe = PathBuf::from(p);
        if exe.exists() { return Some(exe); }
    }
    None
}

fn find_rc() -> Option<PathBuf> {
    let roots = [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ];
    let mut found: Vec<PathBuf> = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else { continue };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let rc = dir.join("x64").join("rc.exe");
            if rc.exists() {
                found.push(rc);
            }
        }
    }
    found.sort();
    found.pop()
}

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/daozai.ico");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=DAOZAI_BUNDLED_CPU_PROBE");
    println!("cargo:rustc-check-cfg=cfg(daozai_bundled_cpu_probe)");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    if env::var_os("CARGO_FEATURE_SDK_JS").is_some() {
        println!("cargo:rerun-if-changed=vendor/daozai-topbar");
        println!("cargo:rerun-if-changed=spike/components/Topbar.cs");
        let compiler=PathBuf::from(env::var_os("WINDIR").expect("需要 Windows 系统目录"))
            .join(r"Microsoft.NET\Framework64\v4.0.30319\csc.exe");
        let bar = Command::new(compiler)
            .args(["/nologo", "/target:exe", "/optimize+", "/codepage:65001",
                "/reference:System.Management.dll", "/reference:System.Web.Extensions.dll"])
            .arg(format!("/out:{}",out_dir.join("daozai-topbar.exe").display()))
            .args([r"spike\components\Topbar.cs",r"vendor\daozai-topbar\TopBarWindow.cs",r"vendor\daozai-topbar\TopBarPopups.cs"])
            .status().expect("无法启动顶部菜单栏组件构建");
        assert!(bar.success(),"顶部菜单栏组件构建失败");
        println!("cargo:rerun-if-changed=vendor/xiaotang-xmas");
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", "vendor/xiaotang-xmas/build.ps1", "-OutputPath"])
            .arg(out_dir.join("daozai-christmas-desktop.exe"))
            .status()
            .expect("无法启动圣诞桌面组件构建");
        assert!(status.success(), "圣诞桌面组件构建失败");
    }
    if let Some(path) = env::var_os("DAOZAI_BUNDLED_CPU_PROBE") {
        let path = PathBuf::from(path);
        println!("cargo:rerun-if-changed={}", path.display());
        fs::copy(path, out_dir.join("CpuTemperatureProbe.exe")).expect("无法内置 CPU 采集器");
        println!("cargo:rustc-cfg=daozai_bundled_cpu_probe");
    }
    if let Some(rc) = find_rc() {
        let out = out_dir.join("daozai.res");
        let status = Command::new(&rc)
            .arg("/nologo")
            .arg("/fo")
            .arg(&out)
            .arg("app.rc")
            .status();
        if !status.map(|s| s.success()).unwrap_or(false) {
            println!("cargo:warning=rc.exe 编译 app.rc 失败");
            return;
        }
        println!("cargo:rustc-link-arg={}", out.display());
        return;
    }
    let Some(windres) = find_windres() else {
        println!("cargo:warning=rc.exe / windres.exe 都未找到，跳过图标资源");
        return;
    };
    let out = out_dir.join("daozai_icon.o");
    let status = Command::new(&windres)
        .arg("-i").arg("app.rc")
        .arg("-o").arg(&out)
        .arg("-O").arg("coff")
        .status();
    if !status.map(|s| s.success()).unwrap_or(false) {
        println!("cargo:warning=rc.exe 编译 app.rc 失败");
        return;
    }
    println!("cargo:rustc-link-arg={}", out.display());
}
