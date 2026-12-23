use std::env;

fn main() {
    println!("cargo:rerun-if-env-changed=APRIL_LIB_DIR");

    if env::var("CARGO_FEATURE_APRIL").is_err() {
        return;
    }

    // libaprilasr.so is bundled inside nixpkgs livecaptions because nixpkgs has no
    // standalone april-asr package; the flake devShell and Nix build inject APRIL_LIB_DIR.
    if let Ok(dir) = env::var("APRIL_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
        // Embed rpath so the shared library resolves at runtime.
        println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}");
    }
    println!("cargo:rustc-link-lib=dylib=aprilasr");
}
