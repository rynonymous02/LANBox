use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let ico_candidate_1 = manifest_dir.join("src").join("assets").join("lanbox.ico");
    let ico_candidate_2 = manifest_dir.join("..").join("src").join("assets").join("lanbox.ico");
    let ico_path = if ico_candidate_1.exists() {
        ico_candidate_1
    } else if ico_candidate_2.exists() {
        ico_candidate_2
    } else {
        return;
    };

    println!("cargo:rerun-if-changed={}", ico_path.display());

    let manifest_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="*" name="LANBox" type="win32"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#;
    let manifest_path = out_dir.join("lanbox.manifest");
    if std::fs::write(&manifest_path, manifest_xml).is_err() {
        return;
    }

    let ico_escaped = ico_path.to_string_lossy().replace('\\', "/");
    let manifest_escaped = manifest_path.to_string_lossy().replace('\\', "/");
    let rc_path = out_dir.join("lanbox.rc");
    let obj_path = out_dir.join("lanbox_res.o");

    let rc_content = format!(
        "1 ICON \"{}\"\n1 24 \"{}\"\n",
        ico_escaped, manifest_escaped
    );
    if std::fs::write(&rc_path, rc_content).is_err() {
        return;
    }

    let status = Command::new("windres")
        .arg(&rc_path)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&obj_path)
        .status();

    if matches!(status, Ok(s) if s.success()) {
        println!("cargo:rustc-link-arg={}", obj_path.display());
    }
}
