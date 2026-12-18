fn main() {
    // V8 links against several Windows system libraries that are not always
    // pulled in by other dependencies. Make sure the linker sees them so the
    // Windows CI build succeeds.
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rustc-link-lib=advapi32");
        println!("cargo:rustc-link-lib=wevtapi");
    }
}
