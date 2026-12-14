fn main() {
    #[cfg(windows)]
    println!("cargo:rustc-link-arg=/Brepro");
}
