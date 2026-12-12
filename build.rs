use std::path::{Path, PathBuf};

use embed_manifest::manifest::ExecutionLevel;
use embed_manifest::{embed_manifest, new_manifest};

/// Builds in the theme pictures present in assets/themes. They are not in the public
/// repository (illustrations owned by their authors): without them, only the Dark theme exists.
fn theme_pictures() {
    let dir = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets").join("themes");
    let mut code = String::new();
    for (name, file) in [("BEACH", "beach.webp"), ("LIBRARY", "library.png"), ("PINK", "pink.webp")] {
        let path = dir.join(file);
        if path.is_file() {
            code += &format!("const {name}: Option<&[u8]> = Some(include_bytes!({:?}));\n", path.to_string_lossy());
        } else {
            code += &format!("const {name}: Option<&[u8]> = None;\n");
        }
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!("cargo:rerun-if-changed={}", dir.display());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("themes.rs");
    std::fs::write(out, code).expect("cannot write themes.rs");
}

fn main() {
    theme_pictures();
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Writing to a physical disk and running diskpart requires administrator rights.
        // BOOTFORGE_NO_ADMIN=1: test build without elevation (writes to no disk).
        let level = if std::env::var_os("BOOTFORGE_NO_ADMIN").is_some() {
            ExecutionLevel::AsInvoker
        } else {
            ExecutionLevel::RequireAdministrator
        };
        embed_manifest(new_manifest("BootForge").requested_execution_level(level))
            .expect("cannot embed the manifest");
        // File properties (Details tab): name, description, version.
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "BootForge")
            .set("FileDescription", "BootForge - bootable USB drive creator")
            .set("OriginalFilename", "BootForge.exe")
            .set("LegalCopyright", "Free software, no warranty");
        res.compile().expect("cannot embed the version information");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=BOOTFORGE_NO_ADMIN");
}
