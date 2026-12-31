fn main() {
    println!("cargo:rerun-if-changed=native/subtitles.h");
    println!("cargo:rerun-if-changed=native/tempo.c");
    println!("cargo:rerun-if-changed=native/decoder.c");
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=VULKAN_SDK");
    let mut libraries = vec![
        ("avformat", 63),
        ("avcodec", 63),
        ("avutil", 61),
        ("swresample", 7),
        ("swscale", 10),
    ];
    let mut build = cc::Build::new();
    if std::env::var_os("CARGO_FEATURE_AUDIO").is_some() {
        libraries.push(("avfilter", 12));
        build.file("native/tempo.c");
    }
    for (feature, lib) in [("ICC", "lcms2"), ("ASS", "libass")] {
        if std::env::var_os(format!("CARGO_FEATURE_{feature}")).is_some() {
            let pkg = pkg_config::probe_library(lib)
                .unwrap_or_else(|e| panic!("{lib} development files required: {e}"));
            for path in pkg.include_paths {
                build.include(path);
            }
            build.define(&format!("VP_{feature}")[..], None);
        }
    }
    if std::env::var_os("CARGO_FEATURE_ICC").is_some() {
        println!("cargo:rerun-if-changed=native/icc.c");
        build.file("native/icc.c");
    }
    if let Some(root) = std::env::var_os("FFMPEG_DIR") {
        let root = std::path::PathBuf::from(root);
        build.include(root.join("include"));
        println!(
            "cargo:rustc-link-search=native={}",
            root.join("lib").display()
        );
        for (lib, _) in libraries {
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
    } else {
        for (lib, major) in libraries {
            let found = pkg_config::Config::new()
                .statik(false)
                .range_version(major.to_string().as_str()..(major + 1).to_string().as_str())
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
