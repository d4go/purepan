//! 平台安装：替换当前应用并重启。
//!
//! 统一顺序：先拉起一个脱离当前进程的平台安装流程，再由桌面端退出进程。
//! Windows 交给 NSIS 安装器（silent + 自动重启），macOS/Linux 由 shell 脚本在
//! 主进程退出后完成替换，替换失败则把备份移回原位。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 安装结果：`restarted=true` 表示已拉起脱离当前进程的替换/重启流程，桌面端应立即退出；
/// `false` 表示当前环境无法自动替换，需要用户手动安装。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallOutcome {
    pub restarted: bool,
    pub message: String,
}

fn manual(message: impl Into<String>) -> InstallOutcome {
    InstallOutcome {
        restarted: false,
        message: message.into(),
    }
}

// ───────────────────────── Windows ─────────────────────────

#[cfg(target_os = "windows")]
pub fn install_and_restart(pkg: &Path) -> anyhow::Result<InstallOutcome> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    if !pkg.is_file() {
        anyhow::bail!("安装包不存在: {}", pkg.display());
    }
    // /S 静默安装；/PUREPANRESTART 让安装器等旧进程退出后自动拉起新版本。
    Command::new(pkg)
        .args(["/S", "/PUREPANRESTART"])
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(InstallOutcome {
        restarted: true,
        message: "安装程序已启动，应用即将重启".into(),
    })
}

// ───────────────────────── Unix 共用 ─────────────────────────

#[cfg(unix)]
fn sh_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

#[cfg(unix)]
fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(".purepan-update-probe");
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 拉起脱离当前进程的 shell：主进程退出后它继续完成替换与重启。
#[cfg(unix)]
fn spawn_detached_sh(script: &str) -> anyhow::Result<()> {
    use std::process::{Command, Stdio};
    Command::new("sh")
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// 脚本前缀：轮询等待主进程退出。
#[cfg(unix)]
fn wait_for_exit(pid: u32) -> String {
    format!("while kill -0 {pid} 2>/dev/null; do sleep 0.3; done; ")
}

#[cfg(unix)]
fn staging_dir() -> anyhow::Result<PathBuf> {
    let dir = super::download::updates_dir().join("staging");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

// ───────────────────────── macOS ─────────────────────────

#[cfg(target_os = "macos")]
pub fn install_and_restart(pkg: &Path) -> anyhow::Result<InstallOutcome> {
    let running = current_bundle()?;
    let Some(app) = resolve_target_bundle(&running) else {
        return Ok(manual(
            "应用正在从只读的隔离位置运行，请先把它移到「应用程序」后重新打开再更新",
        ));
    };
    let Some(parent) = app.parent() else {
        return Ok(manual("无法定位应用所在目录"));
    };
    if !is_writable(parent) {
        return Ok(manual("应用所在目录不可写，请手动安装"));
    }

    let staging = staging_dir()?;
    zip::ZipArchive::new(std::fs::File::open(pkg)?)?.extract(&staging)?;
    let new_app = std::fs::read_dir(&staging)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .ok_or_else(|| anyhow::anyhow!("安装包中未找到 .app"))?;

    let name = app
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let backup = app.with_file_name(format!("{name}.bak"));

    // 无签名/无公证的包必须清掉 quarantine，否则替换后无法启动。
    let script = format!(
        "{wait}rm -rf {backup}; mv {app} {backup} || exit 1; \
         mv {new} {app} || {{ mv {backup} {app}; exit 1; }}; \
         xattr -cr {app}; open {app}",
        wait = wait_for_exit(std::process::id()),
        app = sh_quote(&app),
        backup = sh_quote(&backup),
        new = sh_quote(&new_app),
    );
    spawn_detached_sh(&script)?;
    Ok(InstallOutcome {
        restarted: true,
        message: "已准备替换并重启".into(),
    })
}

#[cfg(target_os = "macos")]
fn current_bundle() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    exe.ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow::anyhow!("当前不是从 .app 包运行，无法自动替换"))
}

#[cfg(target_os = "macos")]
fn is_translocated(path: &Path) -> bool {
    path.to_string_lossy().contains("AppTranslocation")
}

/// 从 AppTranslocation 隔离路径运行时，cur_exe 指向只读临时副本；
/// 通过 LaunchServices 和常见安装位置定位磁盘上真正的 .app 再执行替换。
#[cfg(target_os = "macos")]
fn resolve_target_bundle(running: &Path) -> Option<PathBuf> {
    if !is_translocated(running) {
        return Some(running.to_path_buf());
    }
    if let Some(path) = registered_app_bundle() {
        if path.is_dir() && path != running && !is_translocated(&path) {
            return Some(path);
        }
    }
    let name = running.file_name()?;
    let mut candidates = vec![Path::new("/Applications").join(name)];
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("Applications").join(name));
    }
    candidates
        .into_iter()
        .find(|path| path.is_dir() && path != running && !is_translocated(path))
}

#[cfg(target_os = "macos")]
fn registered_app_bundle() -> Option<PathBuf> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::NSBundle;

    let bundle_id = NSBundle::mainBundle().bundleIdentifier()?;
    let url = NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&bundle_id)?;
    let path = url.path()?;
    Some(PathBuf::from(path.to_string()))
}

#[cfg(all(test, target_os = "macos"))]
mod macos_install_tests {
    use super::*;

    #[test]
    fn detects_translocation_paths() {
        assert!(is_translocated(Path::new(
            "/private/var/folders/x/T/AppTranslocation/UUID/d/PurePan.app"
        )));
        assert!(!is_translocated(Path::new("/Applications/PurePan.app")));
    }
}

// ───────────────────────── Linux ─────────────────────────

#[cfg(target_os = "linux")]
pub fn install_and_restart(pkg: &Path) -> anyhow::Result<InstallOutcome> {
    use std::process::Command;

    let exe = std::env::current_exe()?;
    let Some(dir) = exe.parent() else {
        return Ok(manual("无法定位程序所在目录"));
    };
    if !is_writable(dir) {
        return Ok(manual("程序所在目录不可写（如 /usr/bin），请手动安装"));
    }

    let staging = staging_dir()?;
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(pkg)
        .arg("-C")
        .arg(&staging)
        .status()?;
    if !status.success() {
        anyhow::bail!("解压安装包失败");
    }
    let new_bin = staging.join("usr/bin/purepan");
    if !new_bin.is_file() {
        anyhow::bail!("安装包中未找到可执行文件");
    }

    let backup = exe.with_extension("old");
    let script = format!(
        "{wait}mv {exe} {backup} || exit 1; \
         cp {new} {exe} || {{ mv {backup} {exe}; exit 1; }}; \
         chmod +x {exe}; {exe} &",
        wait = wait_for_exit(std::process::id()),
        exe = sh_quote(&exe),
        backup = sh_quote(&backup),
        new = sh_quote(&new_bin),
    );
    spawn_detached_sh(&script)?;
    Ok(InstallOutcome {
        restarted: true,
        message: "已准备替换并重启".into(),
    })
}

// ───────────────────────── 其他平台 ─────────────────────────

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub fn install_and_restart(_pkg: &Path) -> anyhow::Result<InstallOutcome> {
    Ok(manual("当前平台不支持自动更新，请手动下载安装"))
}
