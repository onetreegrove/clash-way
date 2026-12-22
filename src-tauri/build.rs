fn main() {
    // MinGW otherwise auto-exports the whole dependency graph when linking
    // the desktop cdylib, exceeding the PE limit of 65,535 exports.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
            println!("cargo:rustc-cdylib-link-arg=-Wl,--exclude-all-symbols");
        }
        // Make Tauri's compiled resources available to the lib test harness too.
        println!(
            "cargo:rustc-link-search=native={}",
            std::env::var("OUT_DIR").unwrap()
        );
    }
    tauri_build::build()
}
