use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    embed_windows_resources();

    // Vendored RNNoise C library (noise reduction).
    // Compiles unconditionally — the Rust FFI wrapper replaces the `nnnoiseless` crate.
    {
        let vendor = std::path::Path::new("vendor/rnnoise");
        cc::Build::new()
            .include(vendor)
            .define("HAVE_CONFIG_H", None)
            .warnings(false)
            .files([
                vendor.join("denoise.c"),
                vendor.join("rnn.c"),
                vendor.join("rnn_data.c"),
                vendor.join("pitch.c"),
                vendor.join("kiss_fft.c"),
                vendor.join("celt_lpc.c"),
            ])
            .compile("rnnoise");
        println!("cargo:rerun-if-changed=vendor/rnnoise");
    }

    // Feature-gated vendored SpeexDSP AEC (echo cancellation only).
    if std::env::var("CARGO_FEATURE_AEC").is_ok() {
        let vendor = std::path::Path::new("vendor/speexdsp");
        cc::Build::new()
            .files([
                vendor.join("mdf.c"),
                vendor.join("fftwrap.c"),
                vendor.join("smallft.c"),
            ])
            .include(vendor)
            .define("HAVE_CONFIG_H", None)
            .define("FLOATING_POINT", None)
            .define("USE_SMALLFT", None)
            .warnings(false)
            .compile("speexdsp");
        println!("cargo:rerun-if-changed=vendor/speexdsp");
    }
}

/// 把应用图标和版本信息嵌入 Windows 可执行文件。
///
/// eframe 的运行时窗口图标只影响窗口/任务栏；资源管理器快捷方式、任务管理器和
/// 属性页读取的是 PE 资源，因此必须用 rc.exe 编译 .res 并链接进 exe。
fn embed_windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let icon_src = manifest_dir.join("icons").join("icon.ico");
    println!("cargo:rerun-if-changed={}", icon_src.display());
    println!("cargo:rerun-if-changed={}", manifest_dir.join("Cargo.toml").display());

    let icon_dst = out_dir.join("app.ico");
    std::fs::copy(&icon_src, &icon_dst).unwrap_or_else(|e| {
        panic!("复制应用图标 {} 失败: {}", icon_src.display(), e)
    });

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let version_commas = version.split('.').map(|p| p.parse::<u16>().unwrap_or(0)).collect::<Vec<_>>();
    let v = |i: usize| version_commas.get(i).copied().unwrap_or(0);
    let rc_path = out_dir.join("app.rc");
    let rc_content = format!(
        r#"1 ICON "app.ico"

1 VERSIONINFO
FILEVERSION {a},{b},{c},{d}
PRODUCTVERSION {a},{b},{c},{d}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "PushToTalk"
            VALUE "FileDescription", "PushToTalk"
            VALUE "FileVersion", "{ver}"
            VALUE "InternalName", "push-to-talk"
            VALUE "OriginalFilename", "push-to-talk.exe"
            VALUE "ProductName", "PushToTalk"
            VALUE "ProductVersion", "{ver}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        a = v(0), b = v(1), c = v(2), d = v(3), ver = version
    );
    std::fs::write(&rc_path, rc_content).expect("写入 app.rc 失败");

    let rc_exe = find_rc_exe().expect(
        "未找到 Windows SDK 的 rc.exe；请安装 Visual Studio C++ 生成工具 / Windows SDK",
    );
    let res_path = out_dir.join("app.res");
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .current_dir(&out_dir)
        .status()
        .unwrap_or_else(|e| panic!("运行 rc.exe 失败 ({}): {}", rc_exe.display(), e));
    if !status.success() {
        panic!("rc.exe 编译资源失败，退出码: {}", status);
    }
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(rc) = std::env::var("RC") {
        let p = PathBuf::from(rc);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };
    let mut kits_roots = Vec::new();
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Ok(root) = std::env::var(var) {
            kits_roots.push(PathBuf::from(root).join("Windows Kits").join("10").join("bin"));
        }
    }
    for root in kits_roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort_by_key(|p| version_key(&p));
        for dir in versions.into_iter().rev() {
            let candidate = dir.join(arch).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn version_key(path: &Path) -> Vec<u64> {
    path.file_name()
        .map(|n| {
            n.to_string_lossy()
                .split('.')
                .map(|p| p.parse::<u64>().unwrap_or(0))
                .collect()
        })
        .unwrap_or_default()
}