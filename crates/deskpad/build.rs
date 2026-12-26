use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=deskpad.rc");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=../../assets/deskpad.ico");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let rc_path = manifest_dir.join("deskpad.rc");
    let res_obj = out_dir.join("deskpad_res.o");

    let status = Command::new("windres")
        .arg(&rc_path)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&res_obj)
        .current_dir(&manifest_dir)
        .status()
        .expect("Failed to run windres to compile deskpad.rc");

    if !status.success() {
        panic!("windres failed with status: {status}");
    }

    println!("cargo:rustc-link-arg={}", res_obj.display());
}
