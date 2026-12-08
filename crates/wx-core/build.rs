fn main() {
    println!("cargo:rerun-if-changed=src/ocr/vision.m");
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let mut compiler = cc::Build::new();
        if std::env::var_os("MACOSX_DEPLOYMENT_TARGET").is_none() {
            compiler.flag("-mmacosx-version-min=11.0");
        }
        compiler
            .file("src/ocr/vision.m")
            .flag("-fobjc-arc")
            .warnings_into_errors(true)
            .compile("wx_vision");
        for framework in [
            "Foundation",
            "Vision",
            "ImageIO",
            "CoreGraphics",
            "CoreMedia",
            "CoreVideo",
            "CoreImage",
            "VideoToolbox",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
