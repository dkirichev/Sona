fn main() {
    // Android: link the native library with 16 KB segment alignment, whatever NDK is
    // doing the linking.
    //
    // Devices on Android 15+ may run with 16 KB memory pages, and a library whose LOAD
    // segments are aligned to 4 KB cannot be mapped there — the app dies at startup with
    // a dlopen failure. NDK r28 and later align to 16 KB by default; r27 and earlier
    // align to 4 KB unless told otherwise. That made the alignment of a release depend
    // on which machine built it: the same source gave a 16 KB library on one box and a
    // 4 KB one on another, and nothing in the build said so. A 16 KB-aligned library
    // loads on 4 KB devices too, so there is no case for leaving it to the toolchain.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-arg=-Wl,-z,max-page-size=16384");
    }
    tauri_build::build();
}
