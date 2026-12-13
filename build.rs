fn main() {
    println!("cargo:rerun-if-changed=native/decoder.c");
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=VULKAN_SDK");
    let libraries = ["avformat", "avcodec", "avutil", "swresample", "swscale"];
    let mut build = cc::Build::new();
    if let Some(root) = std::env::var_os("FFMPEG_DIR") {
        let root = std::path::PathBuf::from(root);
        build.include(root.join("include"));
        println!(
            "cargo:rustc-link-search=native={}",
            root.join("lib").display()
        );
        for lib in libraries {
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
    } else {
        for lib in libraries {
            let found = pkg_config::Config::new()
                .statik(false)
                .probe(&format!("lib{lib}"))
                .unwrap_or_else(|err| panic!("FFmpeg 9 development libraries are required: {err}"));
            for path in found.include_paths {
                build.include(path);
            }
        }
    }
    if let Some(sdk) = std::env::var_os("VULKAN_SDK") {
        build.include(std::path::PathBuf::from(sdk).join("include"));
    }
    build
        .std("c11")
        .file("native/decoder.c")
        .compile("video_player_ffmpeg");
}
