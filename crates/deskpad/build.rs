use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_windows_sdk_rc() -> Option<PathBuf> {
    if let Ok(status) = Command::new("rc.exe").arg("/?").output() {
        if status.status.success() || !status.stdout.is_empty() || !status.stderr.is_empty() {
            return Some(PathBuf::from("rc.exe"));
        }
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };
    let mut roots = Vec::new();
    if let Ok(sdk_dir) = env::var("WindowsSdkDir") {
        roots.push(PathBuf::from(sdk_dir).join("bin"));
    }
    if let Ok(pf86) = env::var("ProgramFiles(x86)") {
        roots.push(PathBuf::from(pf86).join("Windows Kits").join("10").join("bin"));
    }
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join(arch).join("rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        candidates.sort();
        if let Some(newest) = candidates.pop() {
            return Some(newest);
        }
        let direct = root.join(arch).join("rc.exe");
        if direct.is_file() {
            return Some(direct);
        }
    }
    None
}

fn compile_with_windres(rc_path: &Path, manifest_dir: &Path, out_dir: &Path) {
    let res_obj = out_dir.join("deskpad_res.o");
    let status = Command::new("windres")
        .arg(rc_path)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&res_obj)
        .current_dir(manifest_dir)
        .status()
        .expect("Failed to run windres to compile deskpad.rc");
    if !status.success() {
        panic!("windres failed with status: {status}");
    }
    println!("cargo:rustc-link-arg={}", res_obj.display());
}

fn main() {
    println!("cargo:rerun-if-changed=deskpad.rc");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=../../assets/deskpad.ico");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let rc_path = manifest_dir.join("deskpad.rc");
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_env == "msvc" {
        if let Some(rc_exe) = find_windows_sdk_rc() {
            let res_file = out_dir.join("deskpad_res.res");
            let status = Command::new(&rc_exe)
                .arg("/nologo")
                .arg("/fo")
                .arg(&res_file)
                .arg(&rc_path)
                .current_dir(&manifest_dir)
                .status()
                .unwrap_or_else(|e| panic!("Failed to run {}: {e}", rc_exe.display()));
            if !status.success() {
                panic!("rc.exe failed with status: {status}");
            }
            println!("cargo:rustc-link-arg={}", res_file.display());
            return;
        }
    }

    compile_with_windres(&rc_path, &manifest_dir, &out_dir);
}
