// SPDX-License-Identifier: GPL-3.0-only
// Builds Pixel's C bridge over chiaki-ng. With ThirdParty/chiaki/lib/libchiaki.a
// present (scripts/build-chiaki.sh) it links the real backend, compiled with
// exactly the defines chiaki-lib used (they change ChiakiSession's layout);
// without it the bridge compiles to stubs that report Remote Play unavailable.
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo = manifest.join("../../..").canonicalize().unwrap();
    let chiaki = repo.join("ThirdParty/chiaki");
    let lib = chiaki.join("lib");
    println!("cargo:rerun-if-changed=c/pixel_remoteplay.c");
    println!("cargo:rerun-if-changed=c/include/pixel_remoteplay.h");
    println!("cargo:rerun-if-changed={}", lib.join("libchiaki.a").display());
    println!("cargo:rerun-if-changed={}", chiaki.join("DEFINES").display());
    let mut b = cc::Build::new();
    b.file("c/pixel_remoteplay.c").include("c/include").warnings(false);
    if lib.join("libchiaki.a").exists() {
        b.define("PIXEL_HAS_CHIAKI", "1").include(chiaki.join("include"));
        let defines = std::fs::read_to_string(chiaki.join("DEFINES")).unwrap_or("-DCHIAKI_LIB_ENABLE_MBEDTLS".into());
        for d in defines.lines().filter_map(|l| l.trim().strip_prefix("-D")) {
            let (k, v) = d.split_once('=').map(|(k, v)| (k, Some(v))).unwrap_or((d, None));
            b.define(k, v);
        }
        b.compile("pixel_remoteplay");
        println!("cargo:rustc-link-search=native={}", lib.display());
        // Order matters for static archives: chiaki first, its dependencies after.
        let mut names: Vec<String> = std::fs::read_dir(&lib)
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter_map(|n| n.strip_prefix("lib")?.strip_suffix(".a").map(String::from))
            .collect();
        names.sort_by_key(|n| (n != "chiaki", n.clone()));
        for n in names {
            println!("cargo:rustc-link-lib=static={n}");
        }
        for f in ["SystemConfiguration", "CoreFoundation", "Security"] {
            println!("cargo:rustc-link-lib=framework={f}");
        }
        println!("cargo:rustc-cfg=chiaki");
    } else {
        b.compile("pixel_remoteplay");
    }
    println!("cargo::rustc-check-cfg=cfg(chiaki)");
}
